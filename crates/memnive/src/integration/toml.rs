//! Read Codex configuration and edit only the relevant source ranges.

use super::{Error, Result};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, ops::Range, path::Path};
use toml_edit::{Document, Item, Table};

pub(crate) const START: &str = "# memnive:directory:start";
pub(crate) const END: &str = "# memnive:directory:end";

pub(crate) fn directory_block(
    content: &str,
) -> io::Result<Option<(Range<usize>, toml_edit::Document<&str>)>> {
    let mut offset = 0;
    let mut candidates = content.split_inclusive('\n').filter_map(|line| {
        let at = offset;
        offset += line.len();
        match line.trim_end_matches(['\r', '\n']) {
            marker @ (START | END) => Some((at, marker)),
            _ => None,
        }
    });
    let Some(first) = candidates.next() else {
        return Ok(None);
    };
    let document =
        parse(content).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.message))?;
    let mut markers = std::iter::once(first)
        .chain(candidates)
        .filter(|(at, _)| !in_value(document.as_item(), *at));
    match (markers.next(), markers.next(), markers.next()) {
        (None, _, _) => Ok(None),
        (Some((start, START)), Some((end, END)), None) => {
            Ok(Some((start..end + END.len(), document)))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The managed Memnive settings block is incomplete or duplicated.",
        )),
    }
}

/// v0.1.1 recorded Codex-only stops solely in the managed project block.
pub(crate) fn legacy_directory_enabled(directory: &Path) -> Option<bool> {
    let folder = directory.join(".codex");
    if !super::file_paths::removable_directory(&std::fs::symlink_metadata(&folder).ok()?) {
        return None;
    }
    let path = super::file_paths::resolve(&folder.join("config.toml"), false).ok()?;
    let content = std::fs::read_to_string(path).ok()?;
    let (block, document) = directory_block(&content).ok()??;
    let entry = item_at(document.as_item(), &["mcp_servers", "memnive"])?;
    let enabled = entry.get("enabled")?;
    if !block.contains(&entry.span()?.start) || !block.contains(&enabled.span()?.start) {
        return None;
    }
    Some(
        enabled.as_bool()?
            && matches!(
                crate::directory_settings::project_settings(&document).ok()?,
                crate::directory_settings::EffectiveSettings::Enabled(_)
            ),
    )
}

fn invalid() -> Error {
    Error::new(
        "CODEX_CONFIG_INVALID",
        "Codex config.toml contains an invalid TOML statement and was not modified.",
    )
}

/// Report only the location. The parser's Display includes the source line.
pub(crate) fn error_location(content: &str, error: &toml_edit::TomlError) -> String {
    let Some(span) = error.span() else {
        return String::new();
    };
    let prefix = &content[..content.floor_char_boundary(span.start)];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let column = prefix
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .count()
        + 1;
    format!(" at line {line}, column {column}")
}

pub(crate) fn parse(content: &str) -> Result<Document<&str>> {
    Document::parse(content).map_err(|error| {
        Error::with(
            "CODEX_CONFIG_INVALID",
            format!(
                "Codex config.toml contains an invalid TOML statement{} and was not modified.",
                error_location(content, &error)
            ),
            json!({"locator":"user:.codex/config.toml"}),
        )
    })
}

#[cfg(test)]
pub(super) fn validate(content: &str) -> Result<()> {
    parse(content).map(|_| ())
}

pub(crate) fn validate_edit(content: &str, message: &str, remediation: &str) -> Result<()> {
    parse_edit(content, message, remediation).map(|_| ())
}

pub(crate) fn parse_edit<'a>(
    content: &'a str,
    message: &str,
    remediation: &str,
) -> Result<Document<&'a str>> {
    Document::parse(content).map_err(|error| {
        Error::with(
            "CODEX_CONFIG_INVALID",
            format!("{message} (config.toml{})", error_location(content, &error)),
            json!({"remediation": remediation}),
        )
    })
}

#[derive(PartialEq, Eq)]
enum ConfigValue<'a> {
    String(&'a str),
    Integer(i64),
    Float(u64),
    Boolean(bool),
    Datetime(toml_edit::Datetime),
    Array(Vec<Self>),
    Table(BTreeMap<&'a str, Self>),
}

impl<'a> From<&'a toml_edit::Value> for ConfigValue<'a> {
    fn from(value: &'a toml_edit::Value) -> Self {
        match value {
            toml_edit::Value::String(value) => Self::String(value.value()),
            toml_edit::Value::Integer(value) => Self::Integer(*value.value()),
            // Bitwise equality keeps NaN comparable and preserves signed zero.
            toml_edit::Value::Float(value) => Self::Float(value.value().to_bits()),
            toml_edit::Value::Boolean(value) => Self::Boolean(*value.value()),
            toml_edit::Value::Datetime(value) => Self::Datetime(*value.value()),
            toml_edit::Value::Array(values) => Self::Array(values.iter().map(Self::from).collect()),
            toml_edit::Value::InlineTable(table) => Self::Table(
                table
                    .iter()
                    .map(|(key, value)| (key, Self::from(value)))
                    .collect(),
            ),
        }
    }
}

fn outside_entries<'a>(
    table: &'a Table,
    block: &Range<usize>,
) -> BTreeMap<&'a str, ConfigValue<'a>> {
    table
        .iter()
        .filter_map(|(key, item)| Some((key, outside_item(item, block)?)))
        .collect()
}

fn outside_table<'a>(table: &'a Table, block: &Range<usize>) -> Option<ConfigValue<'a>> {
    let entries = outside_entries(table, block);
    let retained_header = table_header(table).is_some_and(|header| !block.contains(&header.start));
    // An owned header can still have user entries below the end marker.
    (!entries.is_empty() || retained_header).then_some(ConfigValue::Table(entries))
}

fn outside_item<'a>(item: &'a Item, block: &Range<usize>) -> Option<ConfigValue<'a>> {
    match item {
        Item::Value(value) => (!value.span().is_some_and(|span| block.contains(&span.start)))
            .then(|| ConfigValue::from(value)),
        Item::Table(table) => outside_table(table, block),
        Item::ArrayOfTables(array) => {
            let entries: Vec<_> = array
                .iter()
                .filter_map(|table| outside_table(table, block))
                .collect();
            (!entries.is_empty()).then_some(ConfigValue::Array(entries))
        }
        Item::None => None,
    }
}

/// Compare user settings using their original table paths and parsed values.
pub(crate) fn check_block_edit(
    with_block: &Document<&str>,
    block: Range<usize>,
    without_block: &Document<&str>,
    locator: &str,
) -> Result<()> {
    check_block_replacement(with_block, block, without_block, 0..0, locator)
}

/// Compare the settings outside each document's managed range.
pub(crate) fn check_block_replacement(
    before: &Document<&str>,
    old_block: Range<usize>,
    after: &Document<&str>,
    new_block: Range<usize>,
    locator: &str,
) -> Result<()> {
    if outside_entries(before.as_table(), &old_block)
        == outside_entries(after.as_table(), &new_block)
    {
        return Ok(());
    }
    Err(Error::with(
        "CODEX_CONFIG_INVALID",
        "Settings following the Memnive managed block belong to a table defined in that block.",
        json!({"locator":locator,"remediation":"Move the settings that follow the Memnive block in the named config.toml into their own table, then retry."}),
    ))
}

pub(super) fn item_at<'a>(root: &'a Item, path: &[&str]) -> Option<&'a Item> {
    path.iter().try_fold(root, |item, key| item.get(*key))
}

pub(crate) fn has_path(item: &Item, path: &[&str]) -> bool {
    if let Some((key, rest)) = path.split_first() {
        if let Some(tables) = item.as_array_of_tables() {
            return tables
                .iter()
                .any(|table| table.get(key).is_some_and(|child| has_path(child, rest)));
        }
        if let Some(array) = item.as_array() {
            return (0..array.len())
                .any(|i| item.get(i).is_some_and(|child| has_path(child, path)));
        }
        return item.get(*key).is_some_and(|child| has_path(child, rest));
    }
    true
}

pub(crate) fn in_value(item: &Item, offset: usize) -> bool {
    match item {
        Item::Value(value) => value.span().is_some_and(|span| span.contains(&offset)),
        Item::Table(table) => table.iter().any(|(_, item)| in_value(item, offset)),
        Item::ArrayOfTables(tables) => tables
            .iter()
            .any(|table| table.iter().any(|(_, item)| in_value(item, offset))),
        Item::None => false,
    }
}

fn table_header(table: &Table) -> Option<Range<usize>> {
    if table.is_dotted() || table.is_implicit() {
        return None;
    }
    table.span()
}

fn line_end(text: &str, offset: usize) -> usize {
    text[offset..]
        .find('\n')
        .map_or(text.len(), |i| offset + i + 1)
}

pub(super) fn newline(text: &str) -> &str {
    if text
        .split_once('\n')
        .is_some_and(|(line, _)| line.ends_with('\r'))
    {
        "\r\n"
    } else {
        "\n"
    }
}

fn quote(text: &str) -> String {
    Value::String(text.to_owned())
        .to_string()
        .replace('\u{7f}', "\\u007f")
}

fn trust_conflict() -> Error {
    Error::with(
        "CODEX_CONFIG_INVALID",
        "Codex config.toml cannot store Hook trust under the existing hooks.state configuration.",
        json!({"remediation":"Use tables for hooks and hooks.state and make each Hook state a table, then retry."}),
    )
}

fn trust_edit(content: &str, document: &Document<&str>, name: &str, hash: &str) -> Result<String> {
    let mut result = content.to_owned();
    let path = ["hooks", "state", name, "trusted_hash"];
    let mut assignment = format!("trusted_hash = {}", quote(hash));

    let mut table_start = 0;
    let mut table_depth = 0;
    let mut inline = None;
    let mut item = document.as_item();
    for (depth, key) in path.iter().enumerate() {
        let Some(child) = item.get(*key) else { break };
        item = child;
        if depth < path.len() - 1 && item.as_table_like().is_none() {
            return Err(trust_conflict());
        }
        if let Some(span) = item.as_table().and_then(table_header) {
            table_start = line_end(content, span.end);
            table_depth = depth + 1;
        }
        if let Some(table) = item.as_inline_table().filter(|table| !table.is_dotted())
            && let Some(span) = table.span()
        {
            inline = Some((span.start + 1, depth + 1, table.is_empty()));
        }
        if depth == path.len() - 1 {
            let span = item.span().ok_or_else(invalid)?;
            let old_value = &content[span.clone()];
            let hash = if old_value.starts_with("'''") && !hash.contains('\'') {
                format!("'''{hash}'''")
            } else if old_value.starts_with('\'') && !hash.contains('\'') {
                format!("'{hash}'")
            } else {
                let hash = quote(hash);
                if old_value.starts_with("\"\"\"") {
                    format!("\"\"{hash}\"\"")
                } else {
                    hash
                }
            };
            result.replace_range(span, &hash);
            return Ok(result);
        }
    }

    let newline = newline(content);
    if let Some((at, depth, empty)) = inline {
        for key in path[depth..path.len() - 1].iter().rev() {
            assignment = format!("{}.{assignment}", quote(key));
        }
        if !empty {
            assignment.push(',');
        }
        result.insert_str(at, &assignment);
    } else if item.as_table().is_some_and(Table::is_dotted) || table_depth == path.len() - 1 {
        for key in path[table_depth..path.len() - 1].iter().rev() {
            assignment = format!("{}.{assignment}", quote(key));
        }
        let separator = if table_start > 0 && !content[..table_start].ends_with('\n') {
            newline
        } else {
            ""
        };
        result.insert_str(table_start, &format!("{separator}{assignment}{newline}"));
    } else {
        let separator = if content.ends_with('\n') { "" } else { newline };
        return Ok(format!(
            "{content}{separator}[hooks.state.{}]{newline}{assignment}{newline}",
            quote(name)
        ));
    }
    Ok(result)
}

pub(super) fn trust(content: &str, hooks: &[Value]) -> Result<String> {
    let mut result = content.to_owned();
    let mut document = parse(result.as_str())?;
    for hook in hooks {
        let name = hook["key"].as_str().ok_or_else(invalid)?;
        let hash = hook["currentHash"].as_str().ok_or_else(invalid)?;
        result = trust_edit(&result, &document, name, hash)?;
        document = Document::parse(result.as_str()).map_err(|error| {
            let mut conflict = trust_conflict();
            conflict.message.push_str(" (config.toml");
            conflict.message.push_str(&error_location(&result, &error));
            conflict.message.push(')');
            conflict
        })?;
    }
    Ok(result)
}

// Preserve comments even when the statement they annotate is removed.
fn statement_range(text: &str, span: Range<usize>) -> Range<usize> {
    let start = text[..span.start].rfind('\n').map_or(0, |i| i + 1);
    let end = line_end(text, span.end);
    if text[span.end..end].contains('#') {
        let prefix = &text[start..span.start];
        let indent = prefix.len() - prefix.trim_start_matches([' ', '\t']).len();
        start + indent..span.end
    } else {
        start..end
    }
}

/// Collect the statements of a table and its descendants, including
/// non-contiguous nested tables and multiline values. Keep independent comments.
fn collect(content: &str, table: &Table, edits: &mut Vec<Range<usize>>) -> Result<()> {
    if let Some(header) = table_header(table) {
        edits.push(statement_range(content, header));
    }
    for (key, item) in table.iter() {
        match item {
            Item::Table(child) => collect(content, child, edits)?,
            Item::ArrayOfTables(array) => {
                for child in array.iter() {
                    collect(content, child, edits)?;
                }
            }
            Item::Value(_) => edits.push(value_statement(content, table, key)?),
            Item::None => {}
        }
    }
    Ok(())
}

fn value_statement(content: &str, table: &Table, key: &str) -> Result<Range<usize>> {
    let start = table
        .key(key)
        .and_then(toml_edit::Key::span)
        .ok_or_else(invalid)?
        .start;
    let end = table.get(key).and_then(Item::span).ok_or_else(invalid)?.end;
    Ok(statement_range(content, start..end))
}

fn without(text: &str, mut edits: Vec<Range<usize>>) -> String {
    edits.sort_unstable_by_key(|span| span.start);
    let mut result = text.to_owned();
    for span in edits.into_iter().rev() {
        result.replace_range(span, "");
    }
    result
}

/// Remove the Memnive MCP server wherever another editor moved its tables.
pub(super) fn without_mcp_server(document: &Document<&str>) -> Result<String> {
    let text = document.raw();
    let mut edits = Vec::new();
    if let Some(servers) = document.get("mcp_servers").and_then(Item::as_inline_table)
        && servers.contains_key("memnive")
    {
        // An inline table cannot be extended with a separate managed table.
        use std::fmt::Write;
        let mut next = text.to_owned();
        let span = value_statement(text, document.as_table(), "mcp_servers")?;
        let mut others = String::new();
        for (key, value) in servers.iter().filter(|(key, _)| *key != "memnive") {
            let value = &text[value.span().ok_or_else(invalid)?];
            write!(
                others,
                "mcp_servers.{} = {value}{}",
                quote(key),
                newline(text)
            )
            .unwrap();
        }
        next.replace_range(span, &others);
        return Ok(next);
    }
    if let Some(servers) = document.get("mcp_servers").and_then(Item::as_table) {
        match servers.get("memnive") {
            Some(Item::Table(server)) => collect(text, server, &mut edits)?,
            Some(Item::ArrayOfTables(array)) => {
                for server in array {
                    collect(text, server, &mut edits)?;
                }
            }
            Some(Item::Value(_)) => edits.push(value_statement(text, servers, "memnive")?),
            _ => {}
        }
    }
    Ok(without(text, edits))
}

pub(super) fn hook_groups<'a>(
    document: &'a Document<&str>,
) -> impl Iterator<Item = (&'a Table, &'a toml_edit::ArrayOfTables)> {
    document
        .get("hooks")
        .and_then(Item::as_table)
        .into_iter()
        .flat_map(Table::iter)
        .flat_map(|(_, event)| event.as_array_of_tables().into_iter().flatten())
        .filter_map(|group| Some((group, group.get("hooks")?.as_array_of_tables()?)))
}

/// Remove inline Hooks whose command is ours, and their group once it holds no other Hook.
pub(super) fn without_hooks(
    document: &Document<&str>,
    ours: impl Fn(&str) -> bool,
) -> Result<String> {
    let text = document.raw();
    let mut edits = Vec::new();
    for (group, hooks) in hook_groups(document) {
        let owned: Vec<_> = hooks
            .iter()
            .filter(|hook| {
                hook.get("command")
                    .and_then(Item::as_str)
                    .is_some_and(&ours)
            })
            .collect();
        if !owned.is_empty() && owned.len() == hooks.len() {
            collect(text, group, &mut edits)?;
        } else {
            for hook in owned {
                collect(text, hook, &mut edits)?;
            }
        }
    }
    Ok(without(text, edits))
}

pub(super) fn without_mcp_subtables(document: &Document<&str>) -> Result<String> {
    let text = document.raw();
    let mut edits = Vec::new();
    if let Some(server) =
        item_at(document.as_item(), &["mcp_servers", "memnive"]).and_then(Item::as_table)
    {
        for (_, item) in server.iter() {
            if let Some(table) = item.as_table() {
                collect(text, table, &mut edits)?;
            } else if let Some(array) = item.as_array_of_tables() {
                for table in array.iter() {
                    collect(text, table, &mut edits)?;
                }
            }
        }
    }
    Ok(without(text, edits))
}

/// Remove trust by hash: Codex's positional hook keys can change between loads.
pub(super) fn untrust(content: &str, hashes: &[String]) -> Result<String> {
    let document = parse(content)?;
    let mut edits = Vec::new();
    let mut inline_edits = Vec::new();
    let root = document.as_item();
    if let Some(states) = item_at(root, &["hooks", "state"]).and_then(Item::as_table_like) {
        for (_, state) in states.iter() {
            let Some(table) = state.as_table_like() else {
                continue;
            };
            let Some((key, value)) = table.get_key_value("trusted_hash") else {
                continue;
            };
            if !value
                .as_str()
                .is_some_and(|hash| hashes.iter().any(|h| h == hash))
            {
                continue;
            }
            let span = value.span().ok_or_else(invalid)?;
            if state.is_inline_table() {
                let value = value.as_value().ok_or_else(invalid)?;
                let start = key
                    .leaf_decor()
                    .prefix()
                    .and_then(toml_edit::RawString::span)
                    .ok_or_else(invalid)?
                    .end;
                let after = value
                    .decor()
                    .suffix()
                    .and_then(toml_edit::RawString::span)
                    .map_or(span.end, |suffix| suffix.end);
                let comma = (content.as_bytes().get(after) == Some(&b',')).then_some(after);
                inline_edits.push((start..span.end, comma));
            } else {
                edits.push(statement_range(
                    content,
                    key.span().ok_or_else(invalid)?.start..span.end,
                ));
                if table.len() == 1
                    && let Some(header) = state.as_table().and_then(table_header)
                {
                    edits.push(statement_range(content, header));
                }
            }
        }
    }
    inline_edits.sort_unstable_by_key(|(span, _)| span.start);
    for (span, comma) in inline_edits.into_iter().rev() {
        let next = edits.last_mut().filter(|next| Some(next.start) == comma);
        if let Some(comma) = comma
            && next.is_none()
        {
            edits.push(comma..comma + 1);
            edits.push(span);
        } else {
            // A group ending at the last entry takes its leading comma.
            let before = content[..span.start].trim_end_matches([' ', '\t', '\r', '\n']);
            let start = before.strip_suffix(',').map_or(span.start, str::len);
            if let Some(next) = next {
                next.start = start;
            } else {
                edits.push(start..span.end);
            }
        }
    }
    edits.sort_unstable_by_key(|span| span.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for edit in edits {
        if let Some(last) = merged.last_mut().filter(|last| edit.start <= last.end) {
            last.end = last.end.max(edit.end);
        } else {
            merged.push(edit);
        }
    }
    let mut result = content.to_owned();
    for edit in merged.into_iter().rev() {
        result.replace_range(edit, "");
    }
    validate_edit(
        &result,
        "Removing Hook trust would make Codex config.toml invalid.",
        "Check the hooks.state tables and remove the Memnive Hook trust entries manually.",
    )?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untrust_preserves_other_hashes_keys_comments_and_line_endings() {
        let hash = format!("sha256:{}", "a".repeat(64));
        let other = format!("sha256:{}", "b".repeat(64));
        for newline in ["\n", "\r\n"] {
            let before = format!("# user\n[hooks.state.\"shifted:1\"]\ntrusted_hash = \"{hash}\"\n# keep\n[hooks.state.\"shifted:2\"]\ntrusted_hash = '{hash}'\nother = true\n[hooks.state.\"other\"]\ntrusted_hash = \"{other}\"\n[hooks.state]\ndotted.trusted_hash = \"{hash}\"\n").replace('\n', newline);
            let expected = format!("# user\n# keep\n[hooks.state.\"shifted:2\"]\nother = true\n[hooks.state.\"other\"]\ntrusted_hash = \"{other}\"\n[hooks.state]\n").replace('\n', newline);
            assert_eq!(
                untrust(&before, std::slice::from_ref(&hash)).unwrap(),
                expected
            );
            assert_eq!(
                untrust(&expected, std::slice::from_ref(&hash)).unwrap(),
                expected
            );
        }
        assert!(untrust("[broken", &[hash]).is_err());
    }
}

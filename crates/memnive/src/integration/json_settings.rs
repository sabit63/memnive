//! Source-preserving edits for agent JSON settings.
use super::{Error, Result};
use jsonc_parser::{
    ParseOptions,
    cst::{CstInputValue, CstNode, CstObject, CstRootNode},
};
use serde_json::{Map, Value};

pub(super) fn document(
    text: &str,
    allow_comments: bool,
) -> std::result::Result<(CstRootNode, CstObject), String> {
    if !allow_comments {
        // The CST token stream can retain comments even with allow_comments disabled.
        serde_json::from_str::<Value>(text).map_err(|error| error.to_string())?;
    }
    let root = CstRootNode::parse(
        text,
        &ParseOptions {
            allow_comments,
            allow_loose_object_property_names: false,
            allow_trailing_commas: false,
            allow_missing_commas: false,
            allow_single_quoted_strings: false,
            allow_hexadecimal_numbers: false,
            allow_unary_plus_numbers: false,
            allow_bare_decimal_point_numbers: false,
            allow_non_finite_numbers: false,
            allow_extended_string_escapes: false,
        },
    )
    .map_err(|error| error.to_string())?;
    fn check_keys(node: &CstNode) -> std::result::Result<(), String> {
        if let Some(object) = node.as_object() {
            let mut names = std::collections::BTreeSet::new();
            for property in object.properties() {
                let name = property.decoded_name().ok_or("Invalid JSON key")?;
                if !names.insert(name) {
                    return Err("Duplicate JSON key".into());
                }
            }
        }
        for child in node.children_exclude_trivia_and_tokens() {
            check_keys(&child)?;
        }
        Ok(())
    }
    check_keys(&root.clone().into())?;
    let object = root
        .object_value()
        .ok_or_else(|| "The root must be a JSON object.".to_owned())?;
    Ok((root, object))
}

pub(super) fn settings(text: &str) -> Result<(CstRootNode, CstObject)> {
    document(text, false).map_err(Error::io)
}

pub(super) fn input(value: Value) -> CstInputValue {
    match value {
        Value::Null => CstInputValue::Null,
        Value::Bool(b) => b.into(),
        Value::Number(n) => CstInputValue::Number(n.to_string()),
        Value::String(s) => s.into(),
        Value::Array(a) => CstInputValue::Array(a.into_iter().map(input).collect()),
        Value::Object(o) => {
            CstInputValue::Object(o.into_iter().map(|(k, v)| (k, input(v))).collect())
        }
    }
}

/// Replace owned Hooks at the position of their group. Preserve all other Hooks,
/// also in a shared group, and the source representation outside the edits.
pub(super) fn edit_hooks(
    text: &str,
    owned: impl Fn(&Value) -> bool,
    fresh: Map<String, Value>,
) -> Result<String> {
    let (root, object) = settings(text)?;
    edit_hook_groups(&object, |hook| Ok(owned(hook)), fresh)?;
    Ok(root.to_string())
}

pub(super) fn preserve_comments(node: &CstNode, preserved: &mut String) {
    if let Some(comment) = node.as_comment() {
        preserved.push_str(&comment.raw_value());
        preserved.push('\n');
    }
    for child in node.children() {
        preserve_comments(&child, preserved);
    }
}

// CST removal consumes adjacent trivia. Keep detached comments as a JSONC
// preamble, even if the enclosing array or object is subsequently removed.
pub(super) fn remove_item(node: CstNode, preserved: &mut String) {
    let mut comments = node.leading_comments_same_line().collect::<Vec<_>>();
    comments.reverse();
    let mut before_comma = node
        .next_siblings()
        .find(|n| !n.is_trivia())
        .is_some_and(|n| n.is_comma());
    comments.extend(
        node.next_siblings()
            .take_while(|n| {
                if n.is_comma() {
                    before_comma = false;
                    return true;
                }
                n.is_whitespace() || n.is_comment() || (before_comma && n.is_newline())
            })
            .filter_map(|n| n.as_comment()),
    );
    preserve_comments(&node, preserved);
    node.remove();
    for comment in comments {
        if comment.parent().is_none() {
            preserved.push_str(&comment.raw_value());
            preserved.push('\n');
        }
    }
}

pub(super) fn edit_hook_groups(
    object: &CstObject,
    owned: impl Fn(&Value) -> Result<bool>,
    mut fresh: Map<String, Value>,
) -> Result<String> {
    let mut preserved = String::new();
    if fresh.is_empty() && object.get("hooks").is_none() {
        return Ok(preserved);
    }
    let hooks = object
        .object_value_or_create("hooks")
        .ok_or_else(|| Error::io("Invalid hooks object"))?;
    for property in hooks.properties() {
        let event = property
            .decoded_name()
            .ok_or_else(|| Error::io("Invalid Hook event name"))?;
        let groups = property
            .array_value()
            .ok_or_else(|| Error::io("Invalid Hook groups"))?;
        let mut removed_at = None;
        for (index, group) in groups.elements().into_iter().enumerate() {
            let value = group
                .to_serde_value()
                .ok_or_else(|| Error::io("Invalid Hook group"))?;
            if fresh
                .get(&event)
                .and_then(Value::as_array)
                .is_some_and(|new| new.as_slice() == std::slice::from_ref(&value))
            {
                fresh.shift_remove(&event);
                continue;
            }
            let hooks = value["hooks"]
                .as_array()
                .ok_or_else(|| Error::io("Invalid Hook group"))?;
            let ours = hooks.iter().map(&owned).collect::<Result<Vec<_>>>()?;
            if !ours.contains(&true) {
                continue;
            }
            if !ours.contains(&false) {
                removed_at.get_or_insert(index);
                remove_item(group, &mut preserved);
                continue;
            }
            let hooks = group
                .as_object()
                .and_then(|group| group.array_value("hooks"))
                .ok_or_else(|| Error::io("Invalid Hook group"))?;
            for (hook, ours) in hooks.elements().into_iter().zip(ours) {
                if ours {
                    remove_item(hook, &mut preserved);
                }
            }
        }
        if let Some(Value::Array(new)) = fresh.shift_remove(&event) {
            let at = removed_at.unwrap_or_else(|| groups.elements().len());
            for (index, value) in new.into_iter().enumerate() {
                groups.insert(at + index, input(value));
            }
        } else if removed_at.is_some() && groups.elements().is_empty() {
            remove_empty(property.into(), &mut preserved);
        }
    }
    for (event, groups) in fresh {
        hooks.append(&event, input(groups));
    }
    if hooks.properties().is_empty() {
        remove_empty(
            object.get("hooks").expect("edited hooks property").into(),
            &mut preserved,
        );
    }
    Ok(preserved)
}

// An otherwise empty JSONC container may still hold the user's comments.
// CST removal also consumes adjacent comments on the same line.
fn remove_empty(node: CstNode, preserved: &mut String) {
    fn commented(node: &CstNode) -> bool {
        node.is_comment() || node.children().iter().any(commented)
    }
    if !commented(&node)
        && node.leading_comments_same_line().next().is_none()
        && !node
            .next_siblings()
            .take_while(|n| n.is_whitespace() || n.is_comment() || n.is_comma())
            .any(|n| n.is_comment())
    {
        remove_item(node, preserved);
    }
}

#[test]
fn removal_preserves_comments_before_a_comma_on_another_line() {
    let text = "{\"mcpServers\":{\"memnive\":{}\n// keep\n, \"other\":{}}}";
    let edited = super::json_mcp::GEMINI.remove(text).unwrap();
    assert_eq!(edited.matches("// keep").count(), 1);
    assert!(edited.contains("\"other\""));
    assert!(!edited.contains("\"memnive\""));
    document(&edited, true).unwrap();
}

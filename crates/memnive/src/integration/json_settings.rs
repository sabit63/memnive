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
    let object = root
        .object_value()
        .ok_or_else(|| "The root must be a JSON object.".to_owned())?;
    Ok((root, object))
}

pub(super) fn settings(text: &str) -> Result<(CstRootNode, CstObject)> {
    document(text, false).map_err(Error::io)
}

pub(super) fn unique_property(object: &CstObject, name: &str) -> Result<()> {
    if object
        .properties()
        .iter()
        .filter(|p| p.decoded_name().as_deref() == Some(name))
        .count()
        > 1
    {
        return Err(Error::io(format!("Duplicate settings property: {name}")));
    }
    Ok(())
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

/// Replace owned groups at their original position. Preserve all other groups
/// and the source representation of properties outside the edits.
pub(super) fn edit_hooks(
    text: &str,
    owned: impl Fn(&str, &Value) -> bool,
    fresh: Map<String, Value>,
) -> Result<String> {
    let (root, object) = settings(text)?;
    edit_hook_groups(&object, |event, group| Ok(owned(event, group)), fresh)?;
    Ok(root.to_string())
}

pub(super) fn edit_hook_groups(
    object: &CstObject,
    owned: impl Fn(&str, &Value) -> Result<bool>,
    mut fresh: Map<String, Value>,
) -> Result<()> {
    unique_property(object, "hooks")?;
    if fresh.is_empty() && object.get("hooks").is_none() {
        return Ok(());
    }
    let hooks = object
        .object_value_or_create("hooks")
        .ok_or_else(|| Error::io("Invalid hooks object"))?;
    for property in hooks.properties() {
        let event = property
            .decoded_name()
            .ok_or_else(|| Error::io("Invalid Hook event name"))?;
        unique_property(&hooks, &event)?;
        let groups = property
            .array_value()
            .ok_or_else(|| Error::io("Invalid Hook groups"))?;
        let mut removed_at = None;
        for (index, group) in groups.elements().into_iter().enumerate() {
            let value = group
                .to_serde_value()
                .ok_or_else(|| Error::io("Invalid Hook group"))?;
            if owned(&event, &value)? {
                removed_at.get_or_insert(index);
                group.remove();
            }
        }
        if let Some(Value::Array(new)) = fresh.shift_remove(&event) {
            let at = removed_at.unwrap_or_else(|| groups.elements().len());
            for (index, value) in new.into_iter().enumerate() {
                groups.insert(at + index, input(value));
            }
        } else if removed_at.is_some() && groups.elements().is_empty() {
            remove_empty(property.into());
        }
    }
    for (event, groups) in fresh {
        hooks.append(&event, input(groups));
    }
    if hooks.properties().is_empty() {
        remove_empty(object.get("hooks").expect("edited hooks property").into());
    }
    Ok(())
}

// An otherwise empty JSONC container may still hold the user's comments.
// CST removal also consumes adjacent comments on the same line.
fn remove_empty(node: CstNode) {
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
        node.remove();
    }
}

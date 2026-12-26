#[cfg(feature = "mcp")]
pub(crate) use crate::presentation::export::code;

#[cfg(feature = "mcp")]
pub(crate) fn quote(value: &str) -> String {
    use std::fmt::Write as _;
    let mut quoted = String::new();
    for line in value.split('\n') {
        writeln!(quoted, "> {line}").expect("writing into a String cannot fail");
    }
    quoted
}

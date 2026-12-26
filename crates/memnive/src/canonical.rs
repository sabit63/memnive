//! Canonical JSON bytes for capture identities, configuration fingerprints and backup manifests.
use serde_json::Value;

/// Object keys sort as UTF-16 strings and numbers serialize as ECMAScript
/// doubles. Callers omit absent fields; JSON null remains significant.
///
/// # Panics
/// Panics if a JSON number cannot be converted to `f64` or JSON serialization
/// violates its invariants.
pub fn canonical_bytes(value: &Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    write(value, &mut bytes);
    bytes
}
fn write(value: &Value, output: &mut Vec<u8>) {
    match value {
        Value::Object(fields) => {
            let mut entries: Vec<_> = fields.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            output.push(b'{');
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                serde_json::to_writer(&mut *output, key)
                    .expect("serializing a JSON string into a Vec cannot fail");
                output.push(b':');
                write(value, output);
            }
            output.push(b'}');
        }
        Value::Array(values) => {
            output.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                write(value, output);
            }
            output.push(b']');
        }
        Value::Number(value) => {
            let mut buffer = ryu_js::Buffer::new();
            output.extend_from_slice(
                buffer
                    .format(
                        value
                            .as_f64()
                            .expect("JSON numbers have an f64 representation"),
                    )
                    .as_bytes(),
            );
        }
        value => serde_json::to_writer(output, value)
            .expect("serializing a JSON primitive into a Vec cannot fail"),
    }
}

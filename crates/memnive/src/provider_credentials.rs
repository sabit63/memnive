use serde_json::Value;
use std::collections::BTreeSet;

pub use crate::providers::registry::credential_destination_changed;

/// Read a reference from the validated admin.provider.credentials response.
pub fn provider_credential_reference<'a>(
    credentials: &'a Value,
    provider_id: &str,
) -> Option<&'a Value> {
    credentials["providers"]
        .as_array()?
        .iter()
        .find(|row| row["providerId"] == provider_id)?
        .get("credential")
}

pub fn selected_provider_credentials(list: &Value, credentials: &Value) -> BTreeSet<String> {
    let selection = &list["selection"];
    credentials["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["credentialState"] != "saved"
                && (row["providerId"] == selection["generation"]
                    || row["providerId"] == selection["vector"])
        })
        .filter_map(|row| {
            row["credential"]["variableName"]
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

#[test]
fn credentials_are_filtered_by_selection_and_storage() {
    use serde_json::json;
    let credentials = json!({"providers":[
        {"providerId":"a","credentialState":"saved","credential":{"variableName":"A"}},
        {"providerId":"b","credentialState":"missing","credential":{"variableName":"B"}},
        {"providerId":"c","credentialState":"missing","credential":{"variableName":"C"}}
    ]});
    assert_eq!(
        provider_credential_reference(&credentials, "c").unwrap()["variableName"],
        "C"
    );
    assert_eq!(
        selected_provider_credentials(
            &json!({"selection":{"generation":"a","vector":"b"}}),
            &credentials
        ),
        BTreeSet::from(["B".into()])
    );
}

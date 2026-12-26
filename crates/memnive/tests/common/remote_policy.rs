// Fixed capture-v1 fixtures issued for the test fingerprint key. No listener
// or live Worker is needed to exercise Hook admission or the status command.
fn cached_persona_policy(home: &std::path::Path, selected: bool) {
    use memnive::{WorkerSettings, keys::FINGERPRINT_KEY, platform::PlatformPaths};
    use std::{fs, os::unix::fs::PermissionsExt};

    let paths = PlatformPaths::for_home(home).unwrap();
    let registration = Uuid::now_v7();
    let keys = MemoryKeyStore::for_home(home).unwrap();
    keys.create(FINGERPRINT_KEY, &[1; 32]).unwrap();
    keys.ensure_base_keys().unwrap();
    let terminal = serde_json::from_value(json!({"schemaVersion":1,"upstream":{
        "registrationId":registration,"token":"a".repeat(64),"host":"localhost","port":1
    }}))
    .unwrap();
    WorkerSettings::replace(&paths, Some(&terminal)).unwrap();
    Store::for_home(home).unwrap().should_refresh().unwrap();
    let policy = paths
        .root
        .join(format!("capture/policy-{registration}.json"));
    let signed = if selected {
        json!({
            "payload":{"personaGeneration":"12345678-1234-4234-8234-000000000000","scopes":[]},
            "mac":"5b755a1f05491c5e1047f19e356f3de1534a010d1b661daf55b7537c9d9f7269"
        })
    } else {
        json!({
            "payload":{"scopes":[]},
            "mac":"cc1bac39ab3c294b99b23fe5b6a043f88a931d9f6594a4b1fec385a5df09c5b5"
        })
    };
    fs::write(&policy, signed.to_string()).unwrap();
    fs::set_permissions(&policy, fs::Permissions::from_mode(0o600)).unwrap();
}

use sha2::{Digest, Sha256};
use std::{env, fmt::Write, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=MEMNIVE_DASHBOARD_ASSETS_DIR");
    embed_windows_icon();
    if env::var_os("CARGO_FEATURE_DASHBOARD_ASSETS").is_none() {
        return;
    }
    let root = env::var_os("MEMNIVE_DASHBOARD_ASSETS_DIR").map_or_else(
        || {
            PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
                .join("../../packages/dashboard/dist")
        },
        PathBuf::from,
    );
    let root = root.canonicalize().expect(
        "dashboard-assets needs generated UI assets; run pnpm run build or set MEMNIVE_DASHBOARD_ASSETS_DIR",
    );
    let manifest_path = root.join("assets/manifest.json");
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    let manifest_bytes = fs::read(&manifest_path).expect("Dashboard manifest");
    let manifest: serde_json::Value =
        serde_json::from_slice(&manifest_bytes).expect("Dashboard manifest JSON");
    assert_eq!(manifest["schemaVersion"], 1, "Dashboard manifest version");
    let index_bytes = fs::read(root.join("index.html")).expect("Dashboard index.html");
    let index = std::str::from_utf8(&index_bytes).expect("Dashboard HTML UTF-8");
    let mut entries = vec![
        (
            "index.html".to_owned(),
            "text/html; charset=utf-8",
            false,
            index_bytes.clone(),
        ),
        (
            "assets/manifest.json".to_owned(),
            "application/json; charset=utf-8",
            false,
            manifest_bytes,
        ),
    ];
    for (kind, extension, mime) in [
        ("css", "css", "text/css; charset=utf-8"),
        ("javascript", "js", "text/javascript; charset=utf-8"),
        ("icon", "png", "image/png"),
    ] {
        let record = &manifest["assets"][kind];
        let file = record["file"].as_str().expect("Dashboard asset filename");
        let hash = record["sha256"].as_str().expect("Dashboard asset checksum");
        assert!(
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Dashboard checksum format"
        );
        // Accept exactly the build script's filenames, never a manifest path
        // that could embed unrelated files from the developer's machine.
        if kind == "icon" {
            assert_eq!(file, "icon.png");
        } else {
            assert_eq!(file, format!("dashboard.{}.{extension}", &hash[..16]));
        }
        let relative = format!("assets/{file}");
        let bytes = fs::read(root.join(&relative)).expect("Dashboard asset");
        assert_eq!(record["bytes"].as_u64(), Some(bytes.len() as u64));
        let mut actual_hash = String::new();
        for byte in Sha256::digest(&bytes) {
            write!(actual_hash, "{byte:02x}").expect("writing into a String cannot fail");
        }
        assert_eq!(actual_hash, hash, "Dashboard asset checksum");
        assert!(
            index.contains(&format!("\"{relative}\"")),
            "Dashboard index asset reference"
        );
        entries.push((relative, mime, kind != "icon", bytes));
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut source = String::from("pub static ASSETS: &[Asset] = &[\n");
    for (number, (relative, mime, immutable, bytes)) in entries.iter().enumerate() {
        let path = root.join(relative);
        println!("cargo:rerun-if-changed={}", path.display());
        // Copy only the selected assets to OUT_DIR. No runtime file lookup
        // or Node dependency is introduced, and library-only builds skip this.
        fs::write(out.join(format!("dashboard-{number}")), bytes).expect("stage Dashboard asset");
        writeln!(
            source,
            "Asset {{ path: {:?}, content_type: {mime:?}, immutable: {immutable}, bytes: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/dashboard-{number}\")) }},",
            format!("/{relative}"),
        )
        .expect("writing into a String cannot fail");
    }
    source.push_str("];\n");
    fs::write(out.join("dashboard_assets.rs"), source).expect("generate embedded Dashboard assets");
}

/// Give memnive.exe the Dashboard icon that Tauri gives memnive-desktop.exe.
fn embed_windows_icon() {
    if env::var_os("CARGO_FEATURE_CLI").is_none()
        || env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
    {
        return;
    }
    let icon = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../memnive-desktop/icons/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let path = icon.to_str().expect("UTF-8 icon path");
    let script = format!(
        "#pragma code_page(65001)\n1 ICON \"{}\"\n",
        path.replace('\\', "\\\\")
    );
    let rc = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("memnive.rc");
    fs::write(&rc, script).expect("Windows resource script");
    embed_resource::compile_for(&rc, ["memnive"], embed_resource::NONE)
        .manifest_required()
        .expect("Windows resource compiler");
}

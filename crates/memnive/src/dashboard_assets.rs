//! Optional, immutable UI bytes for a host's HTTP adapter. This module does not
//! start a server, initialize a Worker, or read files at runtime.

pub struct Asset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
    pub immutable: bool,
}
impl Asset {
    pub fn cache_control(&self) -> &'static str {
        if self.immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-store"
        }
    }
}
include!(concat!(env!("OUT_DIR"), "/dashboard_assets.rs"));

/// Look up an exact URL pathname (without query or fragment). The HTTP adapter
/// remains responsible for validating Host, Origin, request method and headers.
pub fn get(path: &str) -> Option<&'static Asset> {
    let path = if path == "/" { "/index.html" } else { path };
    ASSETS.iter().find(|asset| asset.path == path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_ui_serves_the_index_and_sets_cache_policy() {
        assert!(std::ptr::eq(get("/").unwrap(), get("/index.html").unwrap()));
        assert_eq!(get("/").unwrap().cache_control(), "no-store");
        assert_eq!(get("/assets/icon.png").unwrap().cache_control(), "no-store");
        for extension in [".css", ".js"] {
            let asset = ASSETS
                .iter()
                .find(|asset| asset.path.ends_with(extension))
                .unwrap();
            assert_eq!(asset.cache_control(), "public, max-age=31536000, immutable");
        }
        for path in [
            "/etc/passwd",
            "/assets/../index.html",
            "/index.html?x=1",
            "/src/main.tsx",
        ] {
            assert!(get(path).is_none(), "{path}");
        }
    }
}

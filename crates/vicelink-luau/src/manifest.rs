//! A resource folder as SixM lays it out (docs/MODDING.md): `resources/<name>/resource.toml`
//! naming the server and client scripts. Read here the same way on every host, with SixM's
//! rules: only the known keys, relative paths inside the folder, scripts in list order.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

/// The most a resource's client part (scripts and text files, paths included) may be. SixM
/// allows 6 MiB; Vice Link sends it over 200-byte reliable lines, so it stays small for now.
pub const MAX_CLIENT_BYTES: usize = 256 * 1024;
/// The most one server script may be.
pub const MAX_SCRIPT_BYTES: usize = 8 * 1024 * 1024;

/// `resource.toml`. Unknown keys are refused, as SixM does.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub server_scripts: Vec<String>,
    #[serde(default)]
    pub client_scripts: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub ui_page: Option<String>,
    #[serde(default = "yes")]
    pub autostart: bool,
    /// Only for SixM's `voice` resource; read so its manifest loads, not used.
    #[serde(default)]
    pub voice: Option<toml::Table>,
}

fn yes() -> bool {
    true
}

/// A folder name SixM accepts: 1-48 ASCII letters, digits, `-` or `_`.
pub fn valid_name(name: &str) -> bool {
    (1..=48).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A path inside the resource folder: relative, `/`-separated, no `..`, no drive or root.
pub fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 240
        && !path.starts_with('/')
        && !path.contains(['\\', ':', '\0'])
        && path.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// A resource read from its folder, ready to start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resource {
    pub name: String,
    pub manifest: Manifest,
    /// Server scripts in load order: (path, source).
    pub server: Vec<(String, String)>,
    /// Client scripts in load order (paths into `client_files`).
    pub client_scripts: Vec<String>,
    /// Everything a player gets: client scripts and `files`, by path.
    pub client_files: BTreeMap<String, String>,
}

impl Resource {
    /// Whether players get anything of it.
    pub fn has_client(&self) -> bool {
        !self.client_scripts.is_empty()
    }

    /// Bytes of its client part (paths and contents).
    pub fn client_bytes(&self) -> usize {
        self.client_files.iter().map(|(p, t)| p.len() + t.len()).sum()
    }
}

/// Reads `dir` (whose last part is the resource's name). The error says what to fix.
pub fn read(dir: &Path) -> Result<Resource, String> {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
    if !valid_name(&name) {
        return Err(format!("the folder name '{name}' is not 1-48 letters, digits, - or _"));
    }
    let toml_path = dir.join("resource.toml");
    if !toml_path.is_file() {
        if dir.join("fxmanifest.lua").is_file() || dir.join("__resource.lua").is_file() {
            return Err("FiveM resources (fxmanifest.lua) are not supported on Vice Link yet".into());
        }
        return Err("no resource.toml in the folder".into());
    }
    let text = std::fs::read_to_string(&toml_path).map_err(|e| format!("resource.toml: {e}"))?;
    let manifest: Manifest = toml::from_str(&text).map_err(|e| format!("resource.toml: {}", e.message()))?;
    let file = |path: &str, max: usize| -> Result<String, String> {
        if !valid_path(path) {
            return Err(format!("'{path}' is not a relative path inside the folder"));
        }
        let full = dir.join(path);
        let meta = std::fs::symlink_metadata(&full).map_err(|e| format!("{path}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{path}: not a plain file"));
        }
        if meta.len() as usize > max {
            return Err(format!("{path}: larger than {} KiB", max / 1024));
        }
        let bytes = std::fs::read(&full).map_err(|e| format!("{path}: {e}"))?;
        String::from_utf8(bytes).map_err(|_| format!("{path}: not UTF-8 text"))
    };
    let mut res = Resource { name, ..Default::default() };
    for p in &manifest.server_scripts {
        res.server.push((p.clone(), file(p, MAX_SCRIPT_BYTES)?));
    }
    for p in manifest.client_scripts.iter().chain(&manifest.files) {
        if !res.client_files.contains_key(p) {
            res.client_files.insert(p.clone(), file(p, MAX_CLIENT_BYTES)?);
        }
    }
    res.client_scripts = manifest.client_scripts.clone();
    if res.client_bytes() > MAX_CLIENT_BYTES {
        return Err(format!("its client part is {} KiB; Vice Link sends at most {} KiB a resource for now", res.client_bytes() / 1024, MAX_CLIENT_BYTES / 1024));
    }
    res.manifest = manifest;
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_paths() {
        assert!(valid_name("hello") && valid_name("my-res_2") && !valid_name("") && !valid_name("a b") && !valid_name(&"a".repeat(49)));
        assert!(valid_path("client.luau") && valid_path("ui/main.css"));
        for bad in ["", "/etc/x", "../x", "a/../b", "a\\b", "c:x", "a//b", "./a"] {
            assert!(!valid_path(bad), "{bad}");
        }
    }

    #[test]
    fn manifest_keys_are_sixms() {
        let m: Manifest = toml::from_str("description = \"d\"\nversion = \"1\"\nserver_scripts = [\"s.luau\"]\n").unwrap();
        assert!(m.autostart && m.server_scripts == ["s.luau"] && m.client_scripts.is_empty());
        assert!(toml::from_str::<Manifest>("nope = 1").is_err());
        assert!(!toml::from_str::<Manifest>("autostart = false").unwrap().autostart);
    }
}

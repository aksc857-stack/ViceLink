//! A resource folder: `resources/<name>/resource.toml` as SixM lays it out (docs/MODDING.md), or
//! `package.toml` (0.24.0, the plan's package format C4.2: binary files, globs, the client's needs
//! for the consent screen). Read here the same way on every host: only the known keys, relative
//! paths inside the folder, scripts in list order, allowed file types only.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The most a resource's client part may be for a mod without `caps::CONTENT`: those get it in
/// 200-byte reliable chat lines, text only.
pub const MAX_CLIENT_BYTES: usize = 256 * 1024;
/// The most one package's client part may be (the plan's D4 default), sent by the content channel.
pub const MAX_PACKAGE_BYTES: usize = 32 << 20;
/// The most files one package sends to players.
pub const MAX_PACKAGE_FILES: usize = 4096;
/// The most one server script may be.
pub const MAX_SCRIPT_BYTES: usize = 8 * 1024 * 1024;
/// File types a package may send to players (C4.3): code, data, web, image, audio, font.
pub const CLIENT_TYPES: [&str; 17] =
    ["luau", "lua", "wasm", "json", "toml", "txt", "csv", "html", "css", "js", "png", "jpg", "webp", "ogg", "wav", "ttf", "otf"];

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

/// `package.toml` (C4.2). Unknown keys are refused. `depends`, `exports`, `[permissions]` and
/// `[settings]` are read and kept for the API 3 work; nothing enforces them yet.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackageToml {
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub api: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub game_builds: Vec<String>,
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
    #[serde(default)]
    pub depends: Vec<String>,
    #[serde(default)]
    pub exports: Vec<String>,
    #[serde(default)]
    pub permissions: Option<toml::Table>,
    #[serde(default)]
    pub client: ClientNeeds,
    #[serde(default)]
    pub settings: Option<toml::Table>,
    /// Reserved (custom game assets, C12): refused until supported.
    #[serde(default)]
    pub stream: Option<toml::Value>,
}

/// What a package's client side needs (`[client]`), shown on the consent screen (C5).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientNeeds {
    /// `none` (default), `standard` or `extended` (C7).
    #[serde(default)]
    pub natives: String,
    /// The tier it can run with if `extended` is refused.
    #[serde(default)]
    pub fallback: String,
    /// `hud`, `web`, ...
    #[serde(default)]
    pub ui: Vec<String>,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default)]
    pub storage: String,
}

/// A resource read from its folder, ready to start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resource {
    pub name: String,
    pub manifest: Manifest,
    /// Title for players (package.toml `title`; the name otherwise).
    pub title: String,
    pub authors: Vec<String>,
    /// Read from `package.toml` (else `resource.toml`).
    pub is_package: bool,
    pub needs: ClientNeeds,
    /// Server scripts in load order: (path, source).
    pub server: Vec<(String, String)>,
    /// Client scripts in load order (paths into `client_files`).
    pub client_scripts: Vec<String>,
    /// Everything a player gets: client scripts and `files`, by path.
    pub client_files: BTreeMap<String, Vec<u8>>,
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

    /// Whether a mod without `caps::CONTENT` can get it: small, and every file text.
    pub fn fits_chat_lines(&self) -> bool {
        self.client_bytes() <= MAX_CLIENT_BYTES && self.client_files.values().all(|b| std::str::from_utf8(b).is_ok())
    }

    /// Its client files as text, for chat lines (a binary file is left out).
    pub fn client_texts(&self) -> BTreeMap<&str, &str> {
        self.client_files.iter().filter_map(|(p, b)| Some((p.as_str(), std::str::from_utf8(b).ok()?))).collect()
    }

    /// Each client file's SHA-256.
    pub fn client_hashes(&self) -> BTreeMap<String, [u8; 32]> {
        self.client_files.iter().map(|(p, b)| (p.clone(), sha256(b))).collect()
    }
}

/// SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lower-case hex of a hash.
pub fn hex(hash: &[u8; 32]) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// A hash from 64 hex digits.
pub fn from_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Whether `path` matches `pattern`, segment by segment: `*` and `?` inside a segment, `**` for
/// any number of segments.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    fn seg(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => seg(&p[1..], s) || (!s.is_empty() && seg(p, &s[1..])),
            (Some(b'?'), Some(_)) => seg(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => seg(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn segs(p: &[&str], s: &[&str]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(&"**"), _) => segs(&p[1..], s) || (!s.is_empty() && segs(p, &s[1..])),
            (Some(a), Some(b)) => seg(a.as_bytes(), b.as_bytes()) && segs(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let p: Vec<&str> = pattern.split('/').collect();
    let s: Vec<&str> = path.split('/').collect();
    segs(&p, &s)
}

/// Every plain file under `dir` as a `/` path, links and hidden folders skipped, at most `most`.
fn list_files(dir: &Path, most: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((d, prefix)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(e.path()) else { continue };
            let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if meta.is_dir() && !name.starts_with('.') {
                stack.push((e.path(), rel));
            } else if meta.is_file() && out.len() < most {
                out.push(rel);
            }
        }
    }
    out.sort();
    out
}

/// A file type players may get.
pub fn client_type_ok(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| CLIENT_TYPES.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Reads `dir` (whose last part is the resource's name). The error says what to fix.
pub fn read(dir: &Path) -> Result<Resource, String> {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
    if !valid_name(&name) {
        return Err(format!("the folder name '{name}' is not 1-48 letters, digits, - or _"));
    }
    let package_path = dir.join("package.toml");
    if package_path.is_file() {
        return read_package(dir, name, &package_path);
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
    let mut res = Resource { title: name.clone(), name, ..Default::default() };
    for p in &manifest.server_scripts {
        res.server.push((p.clone(), text_file(dir, p, MAX_SCRIPT_BYTES)?));
    }
    for p in manifest.client_scripts.iter().chain(&manifest.files) {
        if !res.client_files.contains_key(p) {
            res.client_files.insert(p.clone(), text_file(dir, p, MAX_CLIENT_BYTES)?.into_bytes());
        }
    }
    res.client_scripts = manifest.client_scripts.clone();
    if res.client_bytes() > MAX_CLIENT_BYTES {
        return Err(format!("its client part is {} KiB; resource.toml allows {} KiB (use package.toml for more)", res.client_bytes() / 1024, MAX_CLIENT_BYTES / 1024));
    }
    res.manifest = manifest;
    Ok(res)
}

/// The bytes of `path` in `dir`, at most `max`.
fn file_bytes(dir: &Path, path: &str, max: usize) -> Result<Vec<u8>, String> {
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
    std::fs::read(&full).map_err(|e| format!("{path}: {e}"))
}

fn text_file(dir: &Path, path: &str, max: usize) -> Result<String, String> {
    String::from_utf8(file_bytes(dir, path, max)?).map_err(|_| format!("{path}: not UTF-8 text"))
}

/// A `package.toml` folder (C4.2).
fn read_package(dir: &Path, name: String, toml_path: &Path) -> Result<Resource, String> {
    let text = std::fs::read_to_string(toml_path).map_err(|e| format!("package.toml: {e}"))?;
    let p: PackageToml = toml::from_str(&text).map_err(|e| format!("package.toml: {}", e.message()))?;
    if p.name != name {
        return Err(format!("package.toml names it '{}', but its folder is '{name}'", p.name));
    }
    if p.stream.is_some() {
        return Err("package.toml: stream (custom game assets) is not supported yet".into());
    }
    if !["", "none", "standard", "extended"].contains(&p.client.natives.as_str()) || !["", "none", "standard"].contains(&p.client.fallback.as_str()) {
        return Err(format!("package.toml: [client] natives must be none, standard or extended (fallback: none or standard), not '{}'", p.client.natives));
    }
    let mut res = Resource {
        title: if p.title.is_empty() { name.clone() } else { p.title.clone() },
        authors: p.authors.clone(),
        is_package: true,
        needs: p.client.clone(),
        manifest: Manifest {
            description: p.description.clone(),
            version: p.version.clone(),
            server_scripts: p.server_scripts.clone(),
            client_scripts: p.client_scripts.clone(),
            files: p.files.clone(),
            ui_page: p.ui_page.clone(),
            autostart: p.autostart,
            voice: None,
        },
        name,
        ..Default::default()
    };
    for s in &p.server_scripts {
        res.server.push((s.clone(), text_file(dir, s, MAX_SCRIPT_BYTES)?));
    }
    let all = list_files(dir, MAX_PACKAGE_FILES * 4);
    let mut wanted: Vec<String> = p.client_scripts.clone();
    wanted.extend(p.ui_page.iter().cloned());
    for pattern in &p.files {
        if !valid_path(&pattern.replace(['*', '?'], "x")) {
            return Err(format!("files: '{pattern}' is not a relative path inside the folder"));
        }
        let hits: Vec<&String> = all.iter().filter(|f| glob_match(pattern, f)).collect();
        if hits.is_empty() {
            return Err(format!("files: '{pattern}' matches no file"));
        }
        wanted.extend(hits.into_iter().filter(|f| f.as_str() != "package.toml").cloned());
    }
    let mut total = 0usize;
    for f in wanted {
        if res.client_files.contains_key(&f) {
            continue;
        }
        if !client_type_ok(&f) {
            return Err(format!("{f}: players may only get {} files", CLIENT_TYPES.join(", ")));
        }
        if res.client_files.len() >= MAX_PACKAGE_FILES {
            return Err(format!("more than {MAX_PACKAGE_FILES} files for players"));
        }
        let bytes = file_bytes(dir, &f, MAX_PACKAGE_BYTES)?;
        total += f.len() + bytes.len();
        if total > MAX_PACKAGE_BYTES {
            return Err(format!("its files for players are over {} MiB", MAX_PACKAGE_BYTES >> 20));
        }
        res.client_files.insert(f, bytes);
    }
    for s in &p.client_scripts {
        if std::str::from_utf8(&res.client_files[s]).is_err() {
            return Err(format!("{s}: not UTF-8 text"));
        }
    }
    res.client_scripts = p.client_scripts;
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
    fn globs() {
        for (p, s, ok) in [
            ("assets/*", "assets/logo.png", true),
            ("assets/*", "assets/x/logo.png", false),
            ("data/*.json", "data/items.json", true),
            ("data/*.json", "data/items.txt", false),
            ("**/*.ogg", "a/b/c.ogg", true),
            ("**/*.ogg", "c.ogg", true),
            ("ui/?.css", "ui/a.css", true),
        ] {
            assert_eq!(glob_match(p, s), ok, "{p} {s}");
        }
        let h = sha256(b"abc");
        assert_eq!(hex(&h), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(from_hex(&hex(&h)), Some(h));
        assert_eq!(from_hex("zz"), None);
    }

    #[test]
    fn a_package_folder_reads_with_binary_files_and_needs() {
        let dir = std::env::temp_dir().join(format!("vl-pkg-{}", std::process::id()));
        let d = dir.join("shop");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(d.join("assets")).unwrap();
        std::fs::create_dir_all(d.join("client")).unwrap();
        std::fs::write(d.join("client/main.luau"), "print('hi')").unwrap();
        std::fs::write(d.join("assets/logo.png"), [0x89u8, b'P', b'N', b'G', 0xff, 0x00]).unwrap();
        std::fs::write(d.join("assets/readme.exe"), "no").unwrap();
        let toml = "name = \"shop\"\nversion = \"1.2.0\"\ntitle = \"Corner Shop\"\nclient_scripts = [\"client/main.luau\"]\nfiles = [\"assets/*.png\"]\n[client]\nnatives = \"standard\"\nui = [\"hud\"]\naudio = true\n";
        std::fs::write(d.join("package.toml"), toml).unwrap();
        let r = read(&d).unwrap();
        assert!(r.is_package && r.title == "Corner Shop" && r.needs.natives == "standard" && r.needs.audio);
        assert_eq!(r.client_files.keys().collect::<Vec<_>>(), ["assets/logo.png", "client/main.luau"]);
        assert!(!r.fits_chat_lines(), "a binary file cannot go in chat lines");
        assert_eq!(r.client_hashes().len(), 2);
        std::fs::write(d.join("package.toml"), toml.replace("assets/*.png", "assets/*")).unwrap();
        assert!(read(&d).unwrap_err().contains("readme.exe"), "an .exe is refused");
        std::fs::write(d.join("package.toml"), toml.replace("name = \"shop\"", "name = \"other\"")).unwrap();
        assert!(read(&d).is_err(), "the name must be the folder's");
        std::fs::write(d.join("package.toml"), format!("{toml}nope = 1\n")).unwrap();
        assert!(read(&d).is_err(), "unknown keys are refused");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_keys_are_sixms() {
        let m: Manifest = toml::from_str("description = \"d\"\nversion = \"1\"\nserver_scripts = [\"s.luau\"]\n").unwrap();
        assert!(m.autostart && m.server_scripts == ["s.luau"] && m.client_scripts.is_empty());
        assert!(toml::from_str::<Manifest>("nope = 1").is_err());
        assert!(!toml::from_str::<Manifest>("autostart = false").unwrap().autostart);
    }
}

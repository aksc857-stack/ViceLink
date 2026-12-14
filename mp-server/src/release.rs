// SPDX-License-Identifier: GPL-3.0-or-later
//! Signed releases, the pure part: which release is newest, the release signing key, and
//! checks of `SHA256SUMS.txt` (Ed25519 signature) and of a download (SHA-256). Used by
//! `vicelink-server update` and by `examples/sign_release.rs`. No network or files here.
//!
//! A release carries, besides the zips:
//! - `vicelink-server-<os>-<arch>[.exe]`: the dedicated server program ([`server_asset_name`]);
//! - `SHA256SUMS.txt`: `<sha256 hex>  <file name>` per line, the server programs included;
//! - `SHA256SUMS.txt.sig`: base64 of the 64-byte Ed25519 signature of `SHA256SUMS.txt`'s exact
//!   bytes, made with the release private key, which is kept outside the repository.

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

/// Public half of the release signing key (Ed25519). Only releases signed with the matching
/// private key are installed by `vicelink-server update`. Replace it (and the PEM copy in
/// `mp-server/deploy/install.sh`) if the key is ever changed: `sign_release pubkey <key file>`.
pub const RELEASE_PUBLIC_KEY: [u8; 32] = [
    0x02, 0xe4, 0x0b, 0x18, 0x13, 0xe3, 0x1c, 0x1b, 0x3d, 0x8f, 0x31, 0x1b, 0x20, 0x79, 0x09, 0xda,
    0x50, 0x9b, 0xfc, 0xb6, 0x83, 0x9e, 0xbe, 0x75, 0x6b, 0x5f, 0xad, 0x50, 0x5a, 0xb6, 0xcd, 0xd9,
];

/// The signed list of checksums in a release.
pub const SUMS_NAME: &str = "SHA256SUMS.txt";
/// Its signature (base64 text).
pub const SIG_NAME: &str = "SHA256SUMS.txt.sig";

/// The release file holding this system's server program, e.g. `vicelink-server-linux-x86_64`
/// or `vicelink-server-windows-x86_64.exe`.
pub fn server_asset_name() -> String {
    format!("vicelink-server-{}-{}{}", std::env::consts::OS, std::env::consts::ARCH, std::env::consts::EXE_SUFFIX)
}

/// `(major, minor, patch, is_stable)` from a tag such as `v0.20.0` or `v0.19.1-pre`.
/// A tag with anything after the numbers (`-pre`, `-rc1`) is a pre-release.
pub fn parse_version(tag: &str) -> Option<(u32, u32, u32, bool)> {
    let t = tag.trim().trim_start_matches(['v', 'V']);
    let (nums, suffix) = t.split_once('-').map_or((t, None), |(n, s)| (n, Some(s)));
    let mut it = nums.split('.').map(|n| n.parse::<u32>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    if it.next().is_some() {
        return None;
    }
    Some((v.0, v.1, v.2, suffix.is_none()))
}

/// Every `tag_name` in a Forgejo/Gitea `GET /repos/{owner}/{repo}/releases` answer, in order.
/// Quotes inside release notes are escaped (`\"`), so they never match.
pub fn release_tags(json: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut rest = json;
    while let Some(at) = rest.find("\"tag_name\"") {
        rest = &rest[at + 10..];
        let v = rest.trim_start().strip_prefix(':').map(str::trim_start).and_then(|s| s.strip_prefix('"'));
        if let Some((tag, _)) = v.and_then(|s| s.split_once('"')) {
            tags.push(tag.to_owned());
        }
    }
    tags
}

/// The newest release tag (pre-releases only when `allow_pre`).
pub fn newest_tag(tags: &[String], allow_pre: bool) -> Option<&String> {
    tags.iter()
        .filter_map(|t| parse_version(t).map(|v| (v, t)))
        .filter(|((_, _, _, stable), _)| *stable || allow_pre)
        .max_by_key(|(v, _)| *v)
        .map(|(_, t)| t)
}

/// SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// The SHA-256 listed for `name` in a `SHA256SUMS.txt` (`<hex>  <name>`, `*<name>` also read).
pub fn listed_sum(sums: &str, name: &str) -> Option<[u8; 32]> {
    sums.lines().find_map(|line| {
        let (h, n) = line.trim_end_matches('\r').split_once(' ')?;
        (n.trim_start().trim_start_matches('*') == name).then(|| unhex::<32>(h)).flatten()
    })
}

/// Checks the base64 Ed25519 signature `sig_b64` of `sums` with `key`.
pub fn verify_sums(sums: &[u8], sig_b64: &str, key: &[u8; 32]) -> Result<(), String> {
    if key.iter().all(|b| *b == 0) {
        return Err("this build has no release key, so it cannot check updates".into());
    }
    let sig = base64_decode(sig_b64.trim()).ok_or("the signature file is not valid base64")?;
    let sig: [u8; 64] = sig.try_into().map_err(|_| "the signature is not 64 bytes")?;
    let key = VerifyingKey::from_bytes(key).map_err(|_| "the release key is not valid")?;
    key.verify_strict(sums, &Signature::from_bytes(&sig))
        .map_err(|_| "the signature does not match: this release was not signed with the Vice Link release key".into())
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Standard base64 with `=` padding; whitespace is ignored.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::new();
    for c in clean.chunks(4) {
        let pad = c.iter().rev().take_while(|b| **b == b'=').count();
        if pad > 2 || c[..4 - pad].contains(&b'=') {
            return None;
        }
        let mut n = 0u32;
        for b in &c[..4 - pad] {
            n = (n << 6) | B64.iter().position(|x| x == b)? as u32;
        }
        n <<= 6 * pad;
        out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
}

/// The public key as a PEM block (`openssl pkeyutl -verify -pubin` reads it; install.sh does).
pub fn public_key_pem(key: &[u8; 32]) -> String {
    let mut der = vec![0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
    der.extend_from_slice(key);
    format!("-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n", base64_encode(&der))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// A throwaway key for tests only (never used for releases).
    fn test_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    #[test]
    fn versions_and_newest_release() {
        assert_eq!(parse_version("v0.20.0"), Some((0, 20, 0, true)));
        assert_eq!(parse_version("v0.19.1-pre"), Some((0, 19, 1, false)));
        assert_eq!(parse_version("0.17.1"), Some((0, 17, 1, true)));
        assert_eq!(parse_version("v1.2"), None);
        assert_eq!(parse_version("v1.2.3.4"), None);
        assert_eq!(parse_version("nightly"), None);
        let tags: Vec<String> = ["v0.19.1-pre", "v0.17.1", "v0.9.0", "v0.17.0", "junk"].map(String::from).to_vec();
        assert_eq!(newest_tag(&tags, false).unwrap(), "v0.17.1");
        assert_eq!(newest_tag(&tags, true).unwrap(), "v0.19.1-pre");
        let same: Vec<String> = ["v0.20.0-pre", "v0.20.0"].map(String::from).to_vec();
        assert_eq!(newest_tag(&same, true).unwrap(), "v0.20.0", "the release beats its own pre-release");
    }

    #[test]
    fn tags_are_read_from_the_api_answer_not_from_notes() {
        let json = r#"[{"id":2,"tag_name":"v0.19.1-pre","body":"see \"tag_name\":\"v9.9.9\" here","assets":[]},{"id":1,"tag_name" : "v0.17.1"}]"#;
        assert_eq!(release_tags(json), vec!["v0.19.1-pre".to_owned(), "v0.17.1".to_owned()]);
        assert!(release_tags("{\"message\":\"not found\"}").is_empty());
    }

    #[test]
    fn sums_lookup() {
        let h = hex(&sha256(b"server"));
        let sums = format!("{}  ViceLink-v1-FULL.zip\n{h}  vicelink-server-linux-x86_64\r\n{h} *vicelink-server-windows-x86_64.exe\n", "ab".repeat(32));
        assert_eq!(listed_sum(&sums, "vicelink-server-linux-x86_64"), Some(sha256(b"server")));
        assert_eq!(listed_sum(&sums, "vicelink-server-windows-x86_64.exe"), Some(sha256(b"server")));
        assert_eq!(listed_sum(&sums, "vicelink-server"), None);
        assert_eq!(listed_sum("zz  x\n", "x"), None);
        assert!(server_asset_name().starts_with(&format!("vicelink-server-{}-", std::env::consts::OS)));
    }

    #[test]
    fn signature_is_checked() {
        let sk = test_key();
        let pk = sk.verifying_key().to_bytes();
        let sums = b"00  a\n";
        let sig = base64_encode(&sk.sign(sums).to_bytes());
        assert_eq!(verify_sums(sums, &sig, &pk), Ok(()));
        assert!(verify_sums(b"00  b\n", &sig, &pk).is_err(), "changed list");
        assert!(verify_sums(sums, &sig, &SigningKey::from_bytes(&[8u8; 32]).verifying_key().to_bytes()).is_err(), "other key");
        assert!(verify_sums(sums, "not base64!", &pk).is_err());
        assert!(verify_sums(sums, &base64_encode(&[1, 2, 3]), &pk).is_err());
        assert!(verify_sums(sums, &sig, &[0; 32]).unwrap_err().contains("no release key"));
    }

    #[test]
    fn base64_round_trip_and_pem() {
        for n in 0..70usize {
            let data: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&data)).unwrap(), data, "{n}");
        }
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
        assert_eq!(base64_decode("TWE=\n").unwrap(), b"Ma");
        assert!(base64_decode("TW=E").is_none());
        assert!(base64_decode("TWE").is_none());
        let pem = public_key_pem(&[0u8; 32]);
        assert!(pem.starts_with("-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA"), "{pem}");
        assert_eq!(public_key_pem(&RELEASE_PUBLIC_KEY).lines().nth(1), Some("MCowBQYDK2VwAyEAAuQLGBPjHBs9jzEbIHkJ2lCb/LaDnr51a1+tUFq2zdk="), "same key as install.sh");
    }
}

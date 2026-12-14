// SPDX-License-Identifier: GPL-3.0-or-later
//! Release signing for `vicelink-server update` (Ed25519 over `SHA256SUMS.txt`).
//!
//! The private key is a file of 64 hex characters (a 32-byte seed). Keep it OUTSIDE the
//! repository and out of every release (a password manager or an offline drive plus one
//! backup). Whoever has it can ship a server update that every owner's server installs.
//!
//! ```text
//! cargo run -p vicelink-mp-server --example sign_release -- keygen <key file>
//! cargo run -p vicelink-mp-server --example sign_release -- pubkey <key file>
//! cargo run -p vicelink-mp-server --example sign_release -- sign <key file> <dir>/SHA256SUMS.txt
//! cargo run -p vicelink-mp-server --example sign_release -- verify <dir>/SHA256SUMS.txt
//! ```

use std::path::{Path, PathBuf};
use std::process::exit;

use ed25519_dalek::{Signer, SigningKey};
use vicelink_mp_server::release::{RELEASE_PUBLIC_KEY, SIG_NAME, base64_encode, hex, public_key_pem, unhex, verify_sums};

const USAGE: &str = "\
sign_release: signs a Vice Link release's SHA256SUMS.txt

  keygen <key file>             make a new private key (never overwrites); prints the public key
  pubkey <key file>             print the public key: Rust constant, hex and PEM
  sign <key file> <SHA256SUMS>  write <SHA256SUMS>.sig (base64), then check it
  verify <SHA256SUMS>           check <SHA256SUMS>.sig with the key built into vicelink-server";

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("sign_release: {msg}");
    exit(1);
}

fn load_key(path: &Path) -> SigningKey {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", path.display())));
    let seed = unhex::<32>(&text).unwrap_or_else(|| fail(format!("{} is not 64 hex characters", path.display())));
    SigningKey::from_bytes(&seed)
}

fn print_public(key: &SigningKey) {
    let pk = key.verifying_key().to_bytes();
    let rows: Vec<String> = pk.chunks(16).map(|r| r.iter().map(|b| format!("0x{b:02x},")).collect::<Vec<_>>().join(" ")).collect();
    println!("Public key (hex): {}", hex(&pk));
    println!("\nmp-server/src/release.rs:\npub const RELEASE_PUBLIC_KEY: [u8; 32] = [\n    {}\n];", rows.join("\n    "));
    println!("\nmp-server/deploy/install.sh (RELEASE_KEY_PEM):\n{}", public_key_pem(&pk));
    if pk != RELEASE_PUBLIC_KEY {
        println!("NOTE: this is not the key built into this vicelink-server yet.");
    }
}

/// 32 bytes straight from the operating system's secure random source.
fn os_random_seed() -> [u8; 32] {
    let mut seed = [0u8; 32];
    #[cfg(unix)]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut seed))
            .unwrap_or_else(|e| fail(format!("cannot read /dev/urandom: {e}")));
    }
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(alg: *mut std::ffi::c_void, buf: *mut u8, len: u32, flags: u32) -> i32;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
        if unsafe { BCryptGenRandom(std::ptr::null_mut(), seed.as_mut_ptr(), 32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) } != 0 {
            fail("BCryptGenRandom failed");
        }
    }
    if seed == [0u8; 32] {
        fail("no secure random source on this system");
    }
    seed
}

fn sig_path(sums: &Path) -> PathBuf {
    sums.with_file_name(SIG_NAME)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["keygen", file] => {
            let path = Path::new(file);
            if path.exists() {
                fail(format!("{} exists: refusing to overwrite a key", path.display()));
            }
            let seed = hex(&os_random_seed());
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            use std::io::Write;
            opts.open(path)
                .and_then(|mut f| f.write_all(format!("{seed}\n").as_bytes()))
                .unwrap_or_else(|e| fail(format!("cannot write {}: {e}", path.display())));
            println!("New private key: {} (keep it secret, outside the repository, with one backup)\n", path.display());
            print_public(&load_key(path));
        }
        ["pubkey", file] => print_public(&load_key(Path::new(file))),
        ["sign", file, sums] => {
            let key = load_key(Path::new(file));
            let sums_path = Path::new(sums);
            let bytes = std::fs::read(sums_path).unwrap_or_else(|e| fail(format!("cannot read {sums}: {e}")));
            let sig = base64_encode(&key.sign(&bytes).to_bytes());
            verify_sums(&bytes, &sig, &key.verifying_key().to_bytes()).unwrap_or_else(|e| fail(e));
            let out = sig_path(sums_path);
            std::fs::write(&out, format!("{sig}\n")).unwrap_or_else(|e| fail(format!("cannot write {}: {e}", out.display())));
            println!("Signed {} -> {}", sums_path.display(), out.display());
            if key.verifying_key().to_bytes() != RELEASE_PUBLIC_KEY {
                println!("WARNING: this key is not the one built into vicelink-server: updates will refuse it.");
            }
        }
        ["verify", sums] => {
            let sums_path = Path::new(sums);
            let bytes = std::fs::read(sums_path).unwrap_or_else(|e| fail(format!("cannot read {sums}: {e}")));
            let sig = std::fs::read_to_string(sig_path(sums_path)).unwrap_or_else(|e| fail(format!("cannot read {SIG_NAME}: {e}")));
            match verify_sums(&bytes, &sig, &RELEASE_PUBLIC_KEY) {
                Ok(()) => println!("OK: {} is signed with the Vice Link release key", sums_path.display()),
                Err(e) => fail(e),
            }
        }
        _ => {
            eprintln!("{USAGE}");
            exit(2);
        }
    }
}

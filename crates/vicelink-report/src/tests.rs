// SPDX-License-Identifier: GPL-3.0-or-later
use super::privacy::*;
use super::*;

/// A fixed test key pair (never used for real reports).
fn test_keys() -> ([u8; 32], [u8; 32]) {
    let private = [7u8; 32];
    (private, public_key_of(&private))
}

fn meta() -> Meta {
    Meta { kind: "client".into(), version: "0.20.0".into(), build: "release windows x86_64".into(), game_build: "1.0.2.1".into(), created_unix: 1_765_000_000, note: "fell through the map".into() }
}

fn sample() -> Bundle {
    let mut b = Bundle::new(meta());
    b.add("ViceLink.log", "12:00:00.000 | INFO  | joined\r\nsecond line\n");
    b.add("mp.ini", "player_name = Bob\n");
    b
}

#[test]
fn roundtrip_keeps_meta_and_files() {
    let (private, public) = test_keys();
    let bundle = sample();
    let file = seal(&bundle, &public).unwrap();
    assert_eq!(&file[..4], b"VLR1");
    assert_eq!(file[4], FORMAT_VERSION);
    assert_eq!(open(&file, &private).unwrap(), bundle);
    // A fresh one-time key each time: two reports of the same bundle differ.
    assert_ne!(seal(&bundle, &public).unwrap(), file);
}

#[test]
fn wrong_key_fails() {
    let (_, public) = test_keys();
    let file = seal(&sample(), &public).unwrap();
    assert_eq!(open(&file, &[8u8; 32]), Err(ReportError::Decrypt));
}

#[test]
fn any_changed_byte_fails() {
    let (private, public) = test_keys();
    let file = seal(&sample(), &public).unwrap();
    for i in [4usize, 5, 20, 36, 37, file.len() / 2, file.len() - 1] {
        let mut bad = file.clone();
        bad[i] ^= 1;
        assert!(open(&bad, &private).is_err(), "byte {i} changed but it still opened");
    }
    assert_eq!(open(&file[..file.len() - 1], &private), Err(ReportError::Decrypt));
    assert_eq!(open(b"VLR2xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", &private), Err(ReportError::NotAReport));
    assert_eq!(open(b"short", &private), Err(ReportError::NotAReport));
}

#[test]
fn size_cap_is_a_clear_error() {
    let (_, public) = test_keys();
    let mut b = Bundle::new(meta());
    b.add("big.log", &"x".repeat(MAX_BUNDLE_BYTES));
    let err = seal(&b, &public).unwrap_err();
    assert!(matches!(err, ReportError::TooBig { max: MAX_BUNDLE_BYTES, .. }));
    assert!(err.to_string().contains("20 MB limit"), "{err}");
}

#[test]
fn placeholder_and_bad_keys_are_refused() {
    assert!(!team_key_is_set(), "replace this test once the real team key is in");
    assert_eq!(seal_for_team(&sample()), Err(ReportError::NoTeamKey));
    assert_eq!(seal(&sample(), &PLACEHOLDER_PUBLIC_KEY), Err(ReportError::BadKey));
}

#[test]
fn keys_and_hex() {
    let (private, public) = generate_keypair().unwrap();
    assert_eq!(public_key_of(&private), public);
    assert_eq!(key_from_hex(&format!(" {}\n", to_hex(&public))), Some(public));
    assert_eq!(key_from_hex("abc"), None);
    assert_eq!(key_from_hex(&"zz".repeat(32)), None);
    let bundle = sample();
    assert_eq!(open(&seal(&bundle, &public).unwrap(), &private).unwrap(), bundle);
}

#[test]
fn names_and_note_are_cleaned() {
    let mut m = meta();
    m.note = format!("my ip is 203.0.113.9 \u{7}{}", "x".repeat(900));
    let mut b = Bundle::new(m);
    b.add("../../evil\\name.txt", "hi");
    b.add("", "empty name");
    assert!(b.meta().note.starts_with("my ip is <ip>") && b.meta().note.chars().count() <= MAX_NOTE_CHARS);
    assert_eq!(b.files()[0].0, "_.._evil_name.txt");
    assert_eq!(b.files()[1].0, "file");
    let (private, public) = test_keys();
    assert_eq!(open(&seal(&b, &public).unwrap(), &private).unwrap(), b);
    assert_eq!(file_name("ViceLink-report", (2026, 12, 14, 9, 5, 7)), "ViceLink-report-2026-12-14_090507.vlr");
}

#[test]
fn mask_ips_hides_addresses_only() {
    assert_eq!(mask_ips("joined from 203.0.113.9:27460 ok"), "joined from <ip>:27460 ok");
    assert_eq!(mask_ips("from [2001:db8::1]:27460"), "from [<ip>]:27460");
    assert_eq!(mask_ips("127.0.0.1:27460 build 1.0.2.1 v0.19.1"), "127.0.0.1:27460 build 1.0.2.1 v0.19.1");
    assert_eq!(mask_ips("LAN 192.168.1.20, x1.2.3.4 999.1.1.1 ع 10.0.0.5"), "LAN <lan-ip>, x1.2.3.4 999.1.1.1 ع <lan-ip>");
    assert_eq!(mask_ips("1.2.3.4.5 and [abc]"), "1.2.3.4.5 and [abc]");
}

#[test]
fn privacy_pass_hides_secrets_emails_and_user_folders() {
    // Built from parts so the repository's privacy check never sees a real-looking one.
    let email = ["sam.player", "example.com"].join("@");
    let win = ["C:", "Users", "Sam Player", "Documents"].join("\\");
    let posix = ["", "home", "sam", "vicelink", "server.ini"].join("/");
    let line = format!("{email} at {win} and {posix} from 198.51.100.4");
    let s = scrub_line(&line);
    for leak in [email.as_str(), "Sam Player", "/sam/", "198.51.100.4"] {
        assert!(!s.contains(leak), "{leak} leaked: {s}");
    }
    assert!(s.contains("<email>") && s.contains("<user>\\Documents") && s.contains("/home/<user>/vicelink"), "{s}");
    assert_eq!(mask_emails("@everyone and a@b and x@y.c1"), "@everyone and a@b and x@y.c1");
    assert_eq!(mask_home_dirs(r"C:\\Users\\bob\\x and /home/ alone"), r"C:\\Users\\<user>\\x and /home/ alone");

    for (raw, want) in [
        ("admin_password = hunter2", "admin_password = <hidden>"),
        ("tunnel_token=abc.def rest", "tunnel_token=<hidden> rest"),
        (r#"{"password":"p w","name":"Bob"}"#, r#"{"password":"<hidden>","name":"Bob"}"#),
        ("Bob typed /login s3cret now", "Bob typed /login <hidden> now"),
        ("/auth 0123abcd", "/auth <hidden>"),
        ("wrong or missing password", "wrong or missing password"),
        ("[admin] wrong /login password from Bob", "[admin] wrong /login <hidden> from Bob"),
    ] {
        assert_eq!(mask_secrets(raw), want);
    }
    assert_eq!(scrub_text("a 203.0.113.9\r\nsecret: x\n\nlast"), "a <ip>\r\nsecret: <hidden>\n\nlast");
}

#[test]
fn ini_redaction_keeps_settings_and_hides_secrets() {
    let ini = "; comment with 203.0.113.9\n[server]\nname = Bob's server\npassword = joinme\nadmin_password =\n\
               tunnel_url = https://mine.example.org\n[network]\ntunnel_token = eyJabc ; note\nport = 27460\n";
    let out = redact_ini(ini, &["tunnel_url"]);
    assert_eq!(
        out,
        "[server]\nname = Bob's server\npassword = <set>\nadmin_password = <empty>\ntunnel_url = <set>\n[network]\ntunnel_token = <set>\nport = 27460\n"
    );
}

#[test]
fn tail_and_counts() {
    let dir = std::env::temp_dir().join(format!("vlr_tail_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("a.log");
    std::fs::write(&f, "line one\nline two\nline three\n").unwrap();
    assert_eq!(tail_text(&f, 1000).unwrap(), "line one\nline two\nline three\n");
    let t = tail_text(&f, 14).unwrap();
    assert!(t.starts_with("[Vice Link report:") && t.ends_with("\nline three\n") && !t.contains("two"), "{t}");
    std::fs::write(&f, "# c\nBob\n\n;x\nAnn\n").unwrap();
    assert_eq!(count_entries(&f), Some(2));
    assert_eq!(count_entries(&dir.join("missing")), None);
    let p = write_new(&dir.join("reports"), "r.vlr", b"x").unwrap();
    assert!(write_new(&dir.join("reports"), "r.vlr", b"y").is_err(), "never overwrites");
    assert_eq!(std::fs::read(p).unwrap(), b"x");
    let _ = std::fs::remove_dir_all(&dir);
}

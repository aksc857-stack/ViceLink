// SPDX-License-Identifier: GPL-3.0-or-later
//! Transport encryption (protocol v5, Vice Link 0.20.0).
//!
//! Every packet between a player and a server is sealed with ChaCha20-Poly1305. Only the
//! server-browser `InfoRequest` / `InfoResponse` and refusals sent before a secure session exists
//! travel in the clear (they carry nothing secret).
//!
//! # Handshake (Noise-NX-like: `-> e`, `<- e, ee, s, es`), one extra round trip for the cookie
//!
//! | Message | Bytes | Layout (after `VLMP`, version `5`, kind) |
//! | --- | --- | --- |
//! | `Init` (C→S, [`KIND_INIT`]) | 128 | client one-time key `e_c[32]`, cookie `[16]` (zero first), zero padding |
//! | `Retry` (S→C, [`KIND_RETRY`]) | 54 | echo `e_c[32]`, cookie `[16]` |
//! | `Accept` (S→C, [`KIND_ACCEPT`]) | 102 | server one-time key `e_s[32]`, server key `s[32]`, confirm `[32]` |
//! | `Data` (both, [`KIND_DATA`]) | plain + 21 | low 32 bits of the counter LE, ciphertext of plain bytes `5..`, tag `[16]` |
//!
//! - The server answers an `Init` without a valid cookie with a stateless `Retry`: the cookie is
//!   an HMAC over the source address, `e_c` and a 30 s time slot under a per-run secret, so a
//!   spoofed source never makes the server do X25519 work or keep state. `Init` is padded to 128
//!   bytes so no answer is larger than the request (no amplification).
//! - `th = SHA-256("ViceLink v5 handshake" | e_c | e_s | s)`; HKDF-SHA256 (salt `th`, input
//!   `DH(e_s, e_c) | DH(s, e_c)`) gives the client→server key, the server→client key and a
//!   confirm key; `confirm = HMAC(confirm key, th)` proves the server holds the secret half of `s`.
//!   `ee` gives forward secrecy (a stolen server key does not open recorded sessions).
//! - Data: nonce = `0u32 | counter u64` (little-endian), one key per direction, so a nonce never
//!   repeats under a key. Only the counter's low 32 bits travel; the receiver rebuilds the full
//!   counter as the one nearest its highest accepted counter (as QUIC rebuilds packet numbers).
//!   A wrong rebuild means a wrong nonce, so the tag fails: a packet only ever opens under the
//!   exact counter it was sealed with, and the replay window works on that full counter. The 10
//!   bytes before the ciphertext (magic, version, kind, short counter) are the associated data, and the whole plain header (type, `seq`, `ack`, `ack_bits`, timestamp)
//!   is inside the ciphertext: nothing of a data packet is unauthenticated. The server writes each
//!   recipient's `ack` / `ack_bits` into its copy before sealing it for that recipient, so that
//!   rewrite is authenticated too.
//! - Replay: a sliding window of [`REPLAY_WINDOW`] counters per direction; older or repeated
//!   counters are dropped before decryption. A key is retired after [`MAX_MESSAGES_PER_KEY`]
//!   packets (the session must be rejoined; at 10 000 packets a second that is ~890 years).
//!
//! # Threat model
//! Protected against anyone on the path (Wi-Fi, ISP, a tunnel relay): reading or changing game
//! traffic, join passwords, account tickets, chat and admin commands; injecting or replaying
//! packets; and impersonating a player's address (a session belongs to whoever did the handshake).
//! A fake server is caught once the client has seen the real one (the client remembers each
//! server's key and refuses a changed key). Joining from the server list also catches it on the
//! very first visit: each server publishes its public key in its heartbeat (`server_key`, set only
//! by the holder of the entry's secret), and the client refuses a server whose key differs from
//! the listed one; a remembered key still wins over the list. Not protected: the first visit by a
//! typed or shared address (trust on first use, unless the key is checked out of band); a
//! dishonest or compromised list service (it could list a wrong key); a second list entry made by
//! someone else that names the same address with their own key (the list does not prove who owns
//! an address); the server-browser `InfoRequest` / `InfoResponse`, which stay plain; the server
//! itself (it sees all traffic of its players by design); packet sizes and timing; and denial of
//! service by someone who can drop packets.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::{
    MAGIC, MAX_DATAGRAM_SIZE, MAX_PACKET_SIZE, MAX_REASON_BYTES, PROTO_VERSION, Packet, PacketType,
    Payload, Refuse, RefuseReason, peek_version,
};

/// Client → server: start a secure session.
pub const KIND_INIT: u8 = 0x81;
/// Server → client: repeat `Init` with this cookie.
pub const KIND_RETRY: u8 = 0x82;
/// Server → client: handshake answer.
pub const KIND_ACCEPT: u8 = 0x83;
/// Either way: a sealed protocol packet.
pub const KIND_DATA: u8 = 0x84;

/// First Vice Link release that speaks protocol v5 (for refusal messages).
pub const SECURE_SINCE: &str = "0.20.0";

const PREFIX_LEN: usize = 6;
/// Counter bytes on the wire (the low 32 bits; see [`rebuild_counter`]).
const COUNTER_LEN: usize = 4;
/// `magic[4] + version[1] + kind[1] + counter[4]`: the associated data of a sealed packet.
pub const DATA_HEADER_LEN: usize = PREFIX_LEN + COUNTER_LEN;
/// Poly1305 tag bytes.
pub const TAG_LEN: usize = 16;
/// Bytes a sealed packet adds to its plain packet (whose `magic + version` it does not repeat).
pub const SEAL_OVERHEAD: usize = DATA_HEADER_LEN + TAG_LEN - 5;
const KEY_LEN: usize = 32;
const COOKIE_LEN: usize = 16;
/// `Init` is padded to this size so no handshake answer is larger than the request.
pub const INIT_LEN: usize = 128;
const RETRY_LEN: usize = PREFIX_LEN + KEY_LEN + COOKIE_LEN;
const ACCEPT_LEN: usize = PREFIX_LEN + KEY_LEN * 3;
/// Packets sent under one key before the session must be rejoined.
pub const MAX_MESSAGES_PER_KEY: u64 = 1 << 48;
/// Most `Retry` answers a client follows in one handshake.
const MAX_RETRIES: u8 = 3;

const WINDOW_WORDS: usize = 16;
/// How far behind the newest counter a packet may arrive and still be accepted.
pub const REPLAY_WINDOW: u64 = (WINDOW_WORDS as u64 - 1) * 64;

/// Why sealing or opening failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecureError {
    /// Not a protocol v5 plain packet (seal) or sealed packet (open).
    NotOurs,
    /// Wrong size or impossible counter.
    Malformed,
    /// Counter already seen or older than the replay window.
    Replayed,
    /// Authentication failed: changed in transit, or sealed under another key.
    BadTag,
    /// The plain packet is larger than [`MAX_PACKET_SIZE`].
    TooLarge,
    /// [`MAX_MESSAGES_PER_KEY`] reached.
    KeysUsedUp,
    /// No secure session with this peer.
    NoSession,
    /// The OS random generator failed.
    NoRandomness,
}

impl fmt::Display for SecureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotOurs => "not a protocol v5 packet",
            Self::Malformed => "malformed sealed packet",
            Self::Replayed => "replayed or too old",
            Self::BadTag => "failed authentication (changed in transit or wrong key)",
            Self::TooLarge => "packet too large to seal",
            Self::KeysUsedUp => "secure session used up its keys",
            Self::NoSession => "no secure session with this peer",
            Self::NoRandomness => "the system random generator failed",
        })
    }
}

impl std::error::Error for SecureError {}

/// Bytes from the OS random source (keys, cookies).
pub fn random_array<const N: usize>() -> Result<[u8; N], SecureError> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|_| SecureError::NoRandomness)?;
    Ok(b)
}

/// Lowercase hex.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses exactly 64 hex digits.
pub fn from_hex32(s: &str) -> Option<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Short human form of a server key (`1a2b-3c4d-5e6f-7a8b-9c0d`), for logs and warnings.
pub fn fingerprint(public: &[u8; 32]) -> String {
    let h = Sha256::digest(public);
    h[..10].chunks(2).map(to_hex).collect::<Vec<_>>().join("-")
}

/// A server's long-term X25519 key. Its `Debug` shows only the fingerprint.
pub struct ServerKey {
    secret: StaticSecret,
    public: [u8; 32],
}

impl ServerKey {
    pub fn generate() -> Result<Self, SecureError> {
        Ok(Self::from_secret(random_array()?))
    }

    pub fn from_secret(bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret).to_bytes();
        Self { secret, public }
    }

    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    /// The secret as 64 hex digits, only for saving it to the key file.
    pub fn secret_hex(&self) -> String {
        to_hex(self.secret.as_bytes())
    }
}

impl fmt::Debug for ServerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ServerKey({})", fingerprint(&self.public))
    }
}

/// Sliding replay window (RFC 6479 style ring of bits).
#[derive(Clone, Debug, Default)]
struct ReplayWindow {
    /// Highest counter accepted + 1 (`0` = none yet).
    next: u64,
    bits: [u64; WINDOW_WORDS],
}

impl ReplayWindow {
    fn slot(n: u64) -> (usize, u64) {
        (((n / 64) % WINDOW_WORDS as u64) as usize, 1u64 << (n % 64))
    }

    fn fresh(&self, n: u64) -> bool {
        if n >= self.next {
            return true;
        }
        if self.next - n > REPLAY_WINDOW {
            return false;
        }
        let (w, b) = Self::slot(n);
        self.bits[w] & b == 0
    }

    /// Records `n` (only after it authenticated).
    fn mark(&mut self, n: u64) {
        if n >= self.next {
            let new_top = n / 64;
            match self.next.checked_sub(1).map(|top| top / 64) {
                Some(old_top) if new_top - old_top < WINDOW_WORDS as u64 => {
                    for w in old_top + 1..=new_top {
                        self.bits[(w % WINDOW_WORDS as u64) as usize] = 0;
                    }
                }
                _ => self.bits = [0; WINDOW_WORDS],
            }
            self.next = n + 1;
        }
        let (w, b) = Self::slot(n);
        self.bits[w] |= b;
    }
}

/// Rebuilds a full counter from its low 32 bits: the value with those bits nearest `next` (the
/// highest accepted counter + 1), RFC 9000 appendix A.3. Exact for any counter within 2^31 of
/// `next`, far beyond the [`REPLAY_WINDOW`] behind it; anything further fails its tag.
fn rebuild_counter(next: u64, low: u32) -> u64 {
    const WIN: u64 = 1 << 32;
    const HALF: u64 = WIN / 2;
    let candidate = (next & !(WIN - 1)) | u64::from(low);
    if next >= HALF && candidate <= next - HALF {
        candidate + WIN
    } else if candidate > next + HALF && candidate >= WIN {
        candidate - WIN
    } else {
        candidate
    }
}

fn nonce(counter: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_le_bytes());
    *Nonce::from_slice(&n)
}

/// One direction-separated secure session (the keys of one handshake).
pub struct Session {
    tx: ChaCha20Poly1305,
    rx: ChaCha20Poly1305,
    tx_next: u64,
    window: ReplayWindow,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session").field("sent", &self.tx_next).field("received_top", &self.window.next).finish()
    }
}

impl Session {
    fn new(tx_key: &[u8; 32], rx_key: &[u8; 32]) -> Self {
        Self {
            tx: ChaCha20Poly1305::new(Key::from_slice(tx_key)),
            rx: ChaCha20Poly1305::new(Key::from_slice(rx_key)),
            tx_next: 0,
            window: ReplayWindow::default(),
        }
    }

    /// Seals an encoded plain packet (`VLMP`, version 5, ...) for the peer.
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, SecureError> {
        if plain.len() < PREFIX_LEN || plain[..4] != MAGIC || plain[4] != PROTO_VERSION {
            return Err(SecureError::NotOurs);
        }
        if plain.len() > MAX_PACKET_SIZE {
            return Err(SecureError::TooLarge);
        }
        if self.tx_next >= MAX_MESSAGES_PER_KEY {
            return Err(SecureError::KeysUsedUp);
        }
        let counter = self.tx_next;
        self.tx_next += 1;
        let mut out = Vec::with_capacity(plain.len() + SEAL_OVERHEAD);
        out.extend_from_slice(&MAGIC);
        out.push(PROTO_VERSION);
        out.push(KIND_DATA);
        out.extend_from_slice(&(counter as u32).to_le_bytes()); // low bits only; nonce uses all 64
        out.extend_from_slice(&plain[5..]);
        let (aad, body) = out.split_at_mut(DATA_HEADER_LEN);
        let tag = self.tx.encrypt_in_place_detached(&nonce(counter), aad, body).map_err(|_| SecureError::TooLarge)?;
        out.extend_from_slice(&tag);
        Ok(out)
    }

    /// Opens a sealed packet from the peer into the plain packet it carried.
    pub fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>, SecureError> {
        if sealed.len() < PREFIX_LEN || sealed[..4] != MAGIC || sealed[4] != PROTO_VERSION || sealed[5] != KIND_DATA {
            return Err(SecureError::NotOurs);
        }
        if sealed.len() <= DATA_HEADER_LEN + TAG_LEN || sealed.len() > MAX_DATAGRAM_SIZE {
            return Err(SecureError::Malformed);
        }
        let mut c = [0u8; COUNTER_LEN];
        c.copy_from_slice(&sealed[PREFIX_LEN..DATA_HEADER_LEN]);
        let counter = rebuild_counter(self.window.next, u32::from_le_bytes(c));
        if counter >= MAX_MESSAGES_PER_KEY {
            return Err(SecureError::Malformed);
        }
        if !self.window.fresh(counter) {
            return Err(SecureError::Replayed);
        }
        let (body, tag) = sealed[DATA_HEADER_LEN..].split_at(sealed.len() - DATA_HEADER_LEN - TAG_LEN);
        let mut out = Vec::with_capacity(5 + body.len());
        out.extend_from_slice(&MAGIC);
        out.push(PROTO_VERSION);
        out.extend_from_slice(body);
        self.rx
            .decrypt_in_place_detached(&nonce(counter), &sealed[..DATA_HEADER_LEN], &mut out[5..], Tag::from_slice(tag))
            .map_err(|_| SecureError::BadTag)?;
        self.window.mark(counter);
        Ok(out)
    }
}

struct Keys {
    c2s: [u8; 32],
    s2c: [u8; 32],
    confirm: [u8; 32],
}

fn transcript(e_c: &[u8; 32], e_s: &[u8; 32], s: &[u8; 32]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"ViceLink v5 handshake")
        .chain_update(e_c)
        .chain_update(e_s)
        .chain_update(s)
        .finalize()
        .into()
}

fn derive(th: &[u8; 32], ee: &[u8; 32], es: &[u8; 32]) -> Keys {
    let mut ikm = [0u8; 64];
    ikm[..32].copy_from_slice(ee);
    ikm[32..].copy_from_slice(es);
    let hk = Hkdf::<Sha256>::new(Some(th), &ikm);
    let mut k = Keys { c2s: [0; 32], s2c: [0; 32], confirm: [0; 32] };
    // 32-byte outputs never exceed HKDF's limit (255 * 32), so expand cannot fail.
    for (info, out) in [(&b"vl5 c2s"[..], &mut k.c2s), (b"vl5 s2c", &mut k.s2c), (b"vl5 confirm", &mut k.confirm)] {
        let _ = hk.expand(info, out);
    }
    k
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    for p in parts {
        m.update(p);
    }
    m
}

fn prefix(kind: u8, len: usize) -> Vec<u8> {
    let mut b = Vec::with_capacity(len);
    b.extend_from_slice(&MAGIC);
    b.push(PROTO_VERSION);
    b.push(kind);
    b
}

/// Message a player sees when the server speaks protocol `theirs` instead of ours.
pub fn server_version_message(theirs: u8) -> String {
    if theirs < PROTO_VERSION {
        // 0.22.0: the version, not "0.20.0 or newer" (0.20.x is protocol v5 and was told that).
        format!("This server runs an older Vice Link (protocol v{theirs}). The host needs to update it to Vice Link {}.", crate::MP_VERSION)
    } else {
        format!("This server runs a newer Vice Link (protocol v{theirs}). Update Vice Link to join it.")
    }
}

/// Message an older client sees from this server (fits [`MAX_REASON_BYTES`]).
pub fn client_too_old_message() -> String {
    format!("This server runs Vice Link {}. Please update Vice Link to join.", crate::MP_VERSION)
}

/// What the client does after a handshake datagram.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // one per handshake; boxing the session buys nothing
pub enum ClientStep {
    /// Not for the handshake (or a forged answer): keep waiting.
    Nothing,
    /// The server asked for its cookie: send [`ClientHandshake::init_packet`] again now.
    Resend,
    /// Done: seal everything with `session`. Check `server_key` against the remembered one.
    Done { session: Session, server_key: [u8; 32] },
    /// The server refused, or speaks another protocol version.
    Refused(String),
}

/// Client side of the handshake.
pub struct ClientHandshake {
    secret: StaticSecret,
    public: [u8; 32],
    cookie: [u8; COOKIE_LEN],
    retries: u8,
    forged: u32,
}

impl ClientHandshake {
    pub fn new() -> Result<Self, SecureError> {
        let secret = StaticSecret::from(random_array::<32>()?);
        let public = PublicKey::from(&secret).to_bytes();
        Ok(Self { secret, public, cookie: [0; COOKIE_LEN], retries: 0, forged: 0 })
    }

    /// `Init` to send (and resend until an answer).
    pub fn init_packet(&self) -> Vec<u8> {
        let mut b = prefix(KIND_INIT, INIT_LEN);
        b.extend_from_slice(&self.public);
        b.extend_from_slice(&self.cookie);
        b.resize(INIT_LEN, 0);
        b
    }

    /// Answers claiming to come from the server that failed verification.
    pub fn forged_replies(&self) -> u32 {
        self.forged
    }

    pub fn on_datagram(&mut self, buf: &[u8]) -> ClientStep {
        match peek_version(buf) {
            None => return ClientStep::Nothing,
            Some(v) if v != PROTO_VERSION => return ClientStep::Refused(server_version_message(v)),
            Some(_) if buf.len() < PREFIX_LEN || buf[..4] != MAGIC => return ClientStep::Nothing,
            Some(_) => {}
        }
        match buf[5] {
            KIND_RETRY if buf.len() == RETRY_LEN && buf[PREFIX_LEN..PREFIX_LEN + KEY_LEN] == self.public => {
                if self.retries >= MAX_RETRIES {
                    return ClientStep::Refused(
                        "The server kept asking to restart the secure handshake. Try again in a moment.".into(),
                    );
                }
                self.retries += 1;
                self.cookie.copy_from_slice(&buf[PREFIX_LEN + KEY_LEN..]);
                ClientStep::Resend
            }
            KIND_ACCEPT if buf.len() == ACCEPT_LEN => match self.finish(buf) {
                Some((session, server_key)) => ClientStep::Done { session, server_key },
                None => {
                    self.forged += 1;
                    ClientStep::Nothing
                }
            },
            t if t == PacketType::Refuse as u8 => match Packet::decode(buf) {
                Ok(Packet { payload: Payload::Refuse(r), .. }) => ClientStep::Refused(r.display_message().to_owned()),
                _ => ClientStep::Nothing,
            },
            _ => ClientStep::Nothing,
        }
    }

    fn finish(&self, buf: &[u8]) -> Option<(Session, [u8; 32])> {
        let key = |i: usize| -> [u8; 32] {
            let mut k = [0u8; 32];
            k.copy_from_slice(&buf[PREFIX_LEN + i * KEY_LEN..PREFIX_LEN + (i + 1) * KEY_LEN]);
            k
        };
        let (e_s, s, confirm) = (key(0), key(1), key(2));
        let ee = self.secret.diffie_hellman(&PublicKey::from(e_s));
        let es = self.secret.diffie_hellman(&PublicKey::from(s));
        if !ee.was_contributory() || !es.was_contributory() {
            return None;
        }
        let th = transcript(&self.public, &e_s, &s);
        let keys = derive(&th, ee.as_bytes(), es.as_bytes());
        hmac(&keys.confirm, &[&th]).verify_slice(&confirm).ok()?;
        Some((Session::new(&keys.c2s, &keys.s2c), s))
    }
}

/// What the server does with one incoming datagram.
#[derive(Debug)]
pub enum ServerInbound {
    /// A plain packet for the session logic (opened, or an allowed unencrypted query).
    Deliver(Vec<u8>),
    /// Send these bytes back to the source exactly as they are; `note` is worth an info log line.
    Reply { bytes: Vec<u8>, note: Option<String> },
    /// Ignore it (reason for a debug log line).
    Drop(&'static str),
}

struct Live {
    session: Session,
    last_rx: Instant,
}

struct Pending {
    client_key: [u8; 32],
    accept: Vec<u8>,
    session: Session,
    at: Instant,
}

/// A session with no valid packet for this long is forgotten (clients ping every second).
pub const SESSION_IDLE: Duration = Duration::from_secs(60);
/// An accepted handshake the client never used is forgotten after this.
const PENDING_TTL: Duration = Duration::from_secs(15);
const COOKIE_SLOT_SECS: u64 = 30;
/// Most secure sessions (live + pending) on one server.
pub const MAX_SESSIONS: usize = 4096;
/// Most secure sessions from one IP address (players behind one router share it).
pub const MAX_SESSIONS_PER_IP: usize = 32;
const HS_BURST: f32 = 8.0;
const HS_PER_SEC: f32 = 2.0;
/// Most new handshakes (X25519 work) per second for the whole server.
pub const MAX_HANDSHAKES_PER_SEC: u32 = 200;
const LEGACY_COOLDOWN: Duration = Duration::from_secs(5);

/// Server side of the secure transport: one per server, sans I/O.
pub struct ServerEndpoint {
    key: ServerKey,
    cookie_key: [u8; 32],
    epoch: Instant,
    live: HashMap<SocketAddr, Live>,
    pending: HashMap<SocketAddr, Pending>,
    buckets: HashMap<SocketAddr, (f32, Instant)>,
    second: (u64, u32),
    refused: HashMap<IpAddr, Instant>,
    /// Load tests from one PC: this IP gets per-address limits like loopback (owner-set only).
    test_ip: Option<IpAddr>,
}

/// Rate limits apply per IP, except on loopback, where each address is its own peer (the
/// WebSocket bridge gives every tunnel player a loopback address of their own).
/// IPv4 peers on a dual-stack socket (Linux) arrive as `::ffff:a.b.c.d`: compare them as IPv4.
fn rate_key(addr: SocketAddr) -> SocketAddr {
    let ip = addr.ip().to_canonical();
    if ip.is_loopback() { SocketAddr::new(ip, addr.port()) } else { SocketAddr::new(ip, 0) }
}

fn addr_bytes(addr: SocketAddr) -> Vec<u8> {
    let mut v = match addr.ip() {
        IpAddr::V4(ip) => ip.octets().to_vec(),
        IpAddr::V6(ip) => ip.octets().to_vec(),
    };
    v.extend_from_slice(&addr.port().to_le_bytes());
    v
}

impl ServerEndpoint {
    pub fn new(key: ServerKey, now: Instant) -> Result<Self, SecureError> {
        Ok(Self {
            key,
            cookie_key: random_array()?,
            epoch: now,
            live: HashMap::new(),
            pending: HashMap::new(),
            buckets: HashMap::new(),
            second: (0, 0),
            refused: HashMap::new(),
            test_ip: None,
        })
    }

    /// Lifts the per-address limits for one IP (each of its ports counts on its own, as on
    /// loopback), for a load test run from one PC. The server-wide limits stay.
    pub fn set_load_test_ip(&mut self, ip: Option<IpAddr>) {
        self.test_ip = ip.map(|ip| ip.to_canonical());
    }

    fn rate_key(&self, addr: SocketAddr) -> SocketAddr {
        let ip = addr.ip().to_canonical();
        if Some(ip) == self.test_ip { SocketAddr::new(ip, addr.port()) } else { rate_key(addr) }
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.key.public()
    }

    /// Live secure sessions.
    pub fn session_count(&self) -> usize {
        self.live.len()
    }

    pub fn on_datagram(&mut self, src: SocketAddr, buf: &[u8], now: Instant) -> ServerInbound {
        let Some(ver) = peek_version(buf) else { return ServerInbound::Drop("not a Vice Link packet") };
        if ver != PROTO_VERSION || buf[..4] != MAGIC {
            return self.other_version(src, buf, ver, now);
        }
        if buf.len() < PREFIX_LEN {
            return ServerInbound::Drop("truncated");
        }
        match buf[5] {
            KIND_DATA => self.open(src, buf, now),
            KIND_INIT => self.init(src, buf, now),
            t if t == PacketType::InfoRequest as u8 => ServerInbound::Deliver(buf.to_vec()),
            _ => ServerInbound::Drop("unencrypted packet"),
        }
    }

    /// Older clients get a refusal they can read (their own version byte), at most once per
    /// [`LEGACY_COOLDOWN`] per IP; anything else goes to the session logic as before.
    fn other_version(&mut self, src: SocketAddr, buf: &[u8], ver: u8, now: Instant) -> ServerInbound {
        if ver > PROTO_VERSION || buf[..4] != MAGIC {
            return ServerInbound::Deliver(buf.to_vec());
        }
        if self.refused.get(&src.ip()).is_some_and(|t| now.saturating_duration_since(*t) < LEGACY_COOLDOWN) {
            return ServerInbound::Drop("older client (already told)");
        }
        let refuse = Refuse { reason: RefuseReason::VersionMismatch, message: client_too_old_message() };
        debug_assert!(refuse.message.len() <= MAX_REASON_BYTES);
        let Ok(mut bytes) = Packet::new(0, 0, 0, 0, Payload::Refuse(refuse)).encode() else {
            return ServerInbound::Drop("could not encode refusal");
        };
        bytes[4] = ver;
        self.refused.insert(src.ip(), now);
        ServerInbound::Reply {
            bytes,
            note: Some(format!(
                "Refused {src}: an older Vice Link (protocol v{ver}); this server needs v{PROTO_VERSION} (Vice Link {}).",
                crate::MP_VERSION
            )),
        }
    }

    fn open(&mut self, src: SocketAddr, buf: &[u8], now: Instant) -> ServerInbound {
        if let Some(l) = self.live.get_mut(&src)
            && let Ok(plain) = l.session.open(buf)
        {
            l.last_rx = now;
            return ServerInbound::Deliver(plain);
        }
        // A new handshake from the same address replaces the live session only once the client
        // uses it, so a replayed `Init` can never cut a player off.
        if let Some(Ok(plain)) = self.pending.get_mut(&src).map(|p| p.session.open(buf))
            && let Some(p) = self.pending.remove(&src)
        {
            self.live.insert(src, Live { session: p.session, last_rx: now });
            return ServerInbound::Deliver(plain);
        }
        ServerInbound::Drop("sealed packet did not open (no session, changed, or replayed)")
    }

    fn cookie(&self, src: SocketAddr, client_key: &[u8; 32], slot: u64) -> Hmac<Sha256> {
        hmac(&self.cookie_key, &[&slot.to_le_bytes(), &addr_bytes(src), client_key])
    }

    fn init(&mut self, src: SocketAddr, buf: &[u8], now: Instant) -> ServerInbound {
        if buf.len() != INIT_LEN {
            return ServerInbound::Drop("bad handshake size");
        }
        let mut client_key = [0u8; 32];
        client_key.copy_from_slice(&buf[PREFIX_LEN..PREFIX_LEN + KEY_LEN]);
        // A repeated Init (our Accept was lost) gets the same Accept: no new key work.
        if let Some(p) = self.pending.get(&src)
            && p.client_key == client_key
        {
            return ServerInbound::Reply { bytes: p.accept.clone(), note: None };
        }
        let cookie = &buf[PREFIX_LEN + KEY_LEN..PREFIX_LEN + KEY_LEN + COOKIE_LEN];
        let slot = now.saturating_duration_since(self.epoch).as_secs() / COOKIE_SLOT_SECS;
        let valid = [Some(slot), slot.checked_sub(1)]
            .into_iter()
            .flatten()
            .any(|s| self.cookie(src, &client_key, s).verify_truncated_left(cookie).is_ok());
        if !valid {
            let mut b = prefix(KIND_RETRY, RETRY_LEN);
            b.extend_from_slice(&client_key);
            b.extend_from_slice(&self.cookie(src, &client_key, slot).finalize().into_bytes()[..COOKIE_LEN]);
            return ServerInbound::Reply { bytes: b, note: None };
        }
        if let Err(why) = self.admit(src, now) {
            let refuse = Refuse { reason: RefuseReason::ServerFull, message: why.into() };
            return match Packet::new(0, 0, 0, 0, Payload::Refuse(refuse)).encode() {
                Ok(bytes) => ServerInbound::Reply { bytes, note: None },
                Err(_) => ServerInbound::Drop("could not encode refusal"),
            };
        }
        match self.accept(&client_key) {
            Ok((accept, session)) => {
                self.pending.insert(src, Pending { client_key, accept: accept.clone(), session, at: now });
                ServerInbound::Reply { bytes: accept, note: None }
            }
            Err(_) => ServerInbound::Drop("handshake key rejected"),
        }
    }

    /// Capacity and rate limits, checked before any X25519 work.
    fn admit(&mut self, src: SocketAddr, now: Instant) -> Result<(), &'static str> {
        const BUSY: &str = "The server is busy with too many connection attempts. Try again in a few seconds.";
        if self.live.len() + self.pending.len() >= MAX_SESSIONS {
            return Err("The server has too many open connections. Try again later.");
        }
        let rk = self.rate_key(src);
        let same = self.live.keys().chain(self.pending.keys()).filter(|a| self.rate_key(**a) == rk).count();
        if same >= MAX_SESSIONS_PER_IP {
            return Err("Too many connections from your address. Close other games on this server and try again.");
        }
        let sec = now.saturating_duration_since(self.epoch).as_secs();
        if self.second.0 != sec {
            self.second = (sec, 0);
        }
        if self.second.1 >= MAX_HANDSHAKES_PER_SEC {
            return Err(BUSY);
        }
        let (tokens, at) = self.buckets.entry(rk).or_insert((HS_BURST, now));
        *tokens = (*tokens + now.saturating_duration_since(*at).as_secs_f32() * HS_PER_SEC).min(HS_BURST);
        *at = now;
        if *tokens < 1.0 {
            return Err(BUSY);
        }
        *tokens -= 1.0;
        self.second.1 += 1;
        Ok(())
    }

    fn accept(&self, client_key: &[u8; 32]) -> Result<(Vec<u8>, Session), SecureError> {
        let e_secret = StaticSecret::from(random_array::<32>()?);
        let e_s = PublicKey::from(&e_secret).to_bytes();
        let ee = e_secret.diffie_hellman(&PublicKey::from(*client_key));
        if !ee.was_contributory() {
            return Err(SecureError::Malformed);
        }
        let es = self.key.secret.diffie_hellman(&PublicKey::from(*client_key));
        let s = self.key.public;
        let th = transcript(client_key, &e_s, &s);
        let keys = derive(&th, ee.as_bytes(), es.as_bytes());
        let mut b = prefix(KIND_ACCEPT, ACCEPT_LEN);
        b.extend_from_slice(&e_s);
        b.extend_from_slice(&s);
        b.extend_from_slice(&hmac(&keys.confirm, &[&th]).finalize().into_bytes());
        Ok((b, Session::new(&keys.s2c, &keys.c2s)))
    }

    /// Seals a plain packet from the session logic for `dst`. Without a session only
    /// `InfoResponse` and `Refuse` may leave, unencrypted; anything else is refused.
    pub fn seal_for(&mut self, dst: SocketAddr, plain: &[u8]) -> Result<Vec<u8>, SecureError> {
        if let Some(l) = self.live.get_mut(&dst) {
            return l.session.seal(plain);
        }
        match plain.get(5).copied().and_then(PacketType::from_u8) {
            Some(PacketType::InfoResponse | PacketType::Refuse) => Ok(plain.to_vec()),
            _ => Err(SecureError::NoSession),
        }
    }

    /// Forgets idle sessions, unused handshakes and old rate-limit state.
    pub fn expire(&mut self, now: Instant) {
        self.live.retain(|_, l| now.saturating_duration_since(l.last_rx) < SESSION_IDLE);
        self.pending.retain(|_, p| now.saturating_duration_since(p.at) < PENDING_TTL);
        self.buckets.retain(|_, (_, at)| now.saturating_duration_since(*at) < Duration::from_secs(30));
        self.refused.retain(|_, t| now.saturating_duration_since(*t) < LEGACY_COOLDOWN);
    }
}

/// A connected (client, server) session pair from a real handshake, for tests.
#[cfg(test)]
pub(crate) fn session_pair() -> (Session, Session) {
    let addr: SocketAddr = "198.51.100.7:40000".parse().unwrap();
    let now = Instant::now();
    let mut srv = ServerEndpoint::new(ServerKey::generate().unwrap(), now).unwrap();
    let mut cli = ClientHandshake::new().unwrap();
    let mut out = cli.init_packet();
    loop {
        let ServerInbound::Reply { bytes, .. } = srv.on_datagram(addr, &out, now) else { panic!("no reply") };
        match cli.on_datagram(&bytes) {
            ClientStep::Resend => out = cli.init_packet(),
            ClientStep::Done { session, .. } => {
                let server = srv.pending.remove(&addr).unwrap().session;
                return (session, server);
            }
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod tests;

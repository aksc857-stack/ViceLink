// SPDX-License-Identifier: GPL-3.0-or-later
//! Proximity voice (0.5.0): push-to-talk capture, per-speaker jitter queues, mixing and
//! playback on the `mp-voice` thread (winmm, 16 kHz; mono mic, stereo out). Frames go to and come from the
//! `mp-net` thread through [`take_outgoing`] / [`on_incoming`]; the game thread is never involved.
//! Distance volume comes from the server (`VoiceMsg::gain`); direction (left / right) from the
//! game thread, which publishes each speaker's pan from the camera ([`set_pans`], 0.7.0).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use vicelink_mp_proto::voice::{AdpcmState, CODEC_IMA_ADPCM, FRAME_SAMPLES, VoiceMsg, decode_frame, encode_frame};

/// Frames buffered per speaker before playing (2 × 20 ms smooths network jitter).
const PRIME_FRAMES: usize = 2;
const MAX_QUEUED: usize = 8;
/// A speaker unheard this long is dropped.
const SPEAKER_IDLE: Duration = Duration::from_secs(5);

static ENABLED: AtomicBool = AtomicBool::new(true);
static TALKING: AtomicBool = AtomicBool::new(false);
/// Playback volume in percent (0..=200).
static VOLUME: AtomicU8 = AtomicU8::new(100);
static OUTBOX: Mutex<VecDeque<VoiceMsg>> = Mutex::new(VecDeque::new());
static MIXER: OnceLock<Mutex<Mixer>> = OnceLock::new();
/// Speaker -> pan (-1 left .. 1 right), written by the game thread each frame.
static PANS: Mutex<Option<HashMap<u16, f32>>> = Mutex::new(None);
/// Never fully in one ear: a voice on your far right still reaches the left a little.
const MAX_PAN: f32 = 0.8;

/// Each speaker's direction from the camera, -1 (left) .. 1 (right); missing = straight ahead.
pub fn set_pans(pans: HashMap<u16, f32>) {
    *PANS.lock().unwrap_or_else(|e| e.into_inner()) = Some(pans);
}

/// Pan of a speaker at `to` heard from a camera at `cam` looking along `forward` (z up).
pub fn pan_for(cam: [f32; 3], forward: [f32; 3], to: [f32; 3]) -> f32 {
    let (dx, dy) = (to[0] - cam[0], to[1] - cam[1]);
    let len = dx.hypot(dy);
    let flen = forward[0].hypot(forward[1]);
    if len < 0.5 || flen < 1e-3 {
        return 0.0;
    }
    // Camera right on the ground plane is (forward.y, -forward.x).
    ((dx * forward[1] - dy * forward[0]) / (len * flen)).clamp(-1.0, 1.0)
}

/// Left / right gains for `pan`, equal power and 1.0 each straight ahead.
fn pan_gains(pan: f32) -> (f32, f32) {
    let t = (pan.clamp(-MAX_PAN, MAX_PAN) + 1.0) * std::f32::consts::FRAC_PI_4;
    (t.cos() * std::f32::consts::SQRT_2, t.sin() * std::f32::consts::SQRT_2)
}

fn mixer() -> &'static Mutex<Mixer> {
    MIXER.get_or_init(|| Mutex::new(Mixer::default()))
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Release);
    if !on {
        TALKING.store(false, Ordering::Release);
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

/// Push-to-talk held (set by the UI thread with the same rules as the scoreboard key).
pub fn set_talking(on: bool) {
    TALKING.store(on && enabled(), Ordering::Release);
}

pub fn talking() -> bool {
    TALKING.load(Ordering::Acquire)
}

pub fn set_volume(percent: u8) {
    VOLUME.store(percent.min(200), Ordering::Release);
}

/// Next frame to send (called by `mp-net` when the server negotiated `caps::VOICE`).
pub fn take_outgoing() -> Option<VoiceMsg> {
    OUTBOX.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
}

fn queue_outgoing(msg: VoiceMsg) {
    let mut q = OUTBOX.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(msg);
    while q.len() > MAX_QUEUED {
        q.pop_front();
    }
}

/// A frame from the server (called by `mp-net`).
pub fn on_incoming(msg: &VoiceMsg) {
    if !enabled() {
        return;
    }
    if let Some(pcm) = decode_frame(&msg.data) {
        mixer().lock().unwrap_or_else(|e| e.into_inner()).push(msg.player_id, msg.frame_seq, msg.gain, pcm, Instant::now());
    }
}

/// Players heard in the last half second (for the HUD).
pub fn speaking(now: Instant) -> Vec<u16> {
    mixer().lock().unwrap_or_else(|e| e.into_inner()).speaking(now)
}

struct Speaker {
    queue: VecDeque<[i16; FRAME_SAMPLES]>,
    last_seq: Option<u16>,
    gain: u8,
    primed: bool,
    heard: Instant,
}

#[derive(Default)]
pub struct Mixer {
    speakers: HashMap<u16, Speaker>,
}

impl Mixer {
    pub fn push(&mut self, id: u16, seq: u16, gain: u8, pcm: [i16; FRAME_SAMPLES], now: Instant) {
        let s = self.speakers.entry(id).or_insert_with(|| Speaker { queue: VecDeque::new(), last_seq: None, gain, primed: false, heard: now });
        // Late or repeated frame: already played past it.
        if s.last_seq.is_some_and(|last| seq.wrapping_sub(last) == 0 || seq.wrapping_sub(last) > 0x8000) {
            return;
        }
        s.last_seq = Some(seq);
        s.gain = gain;
        s.heard = now;
        s.queue.push_back(pcm);
        while s.queue.len() > MAX_QUEUED {
            s.queue.pop_front();
        }
    }

    /// One 20 ms stereo output frame (left, right interleaved), or `None` when nobody is playing.
    pub fn mix(&mut self, volume_pct: u8, pans: &HashMap<u16, f32>, now: Instant) -> Option<[i16; FRAME_SAMPLES * 2]> {
        self.speakers.retain(|_, s| now.saturating_duration_since(s.heard) < SPEAKER_IDLE || !s.queue.is_empty());
        let mut acc = [0i32; FRAME_SAMPLES * 2];
        let mut any = false;
        for (id, s) in self.speakers.iter_mut() {
            if !s.primed && s.queue.len() >= PRIME_FRAMES {
                s.primed = true;
            }
            if !s.primed {
                continue;
            }
            let Some(frame) = s.queue.pop_front() else {
                s.primed = false;
                continue;
            };
            let g = i32::from(s.gain) * i32::from(volume_pct);
            let (gl, gr) = pan_gains(pans.get(id).copied().unwrap_or(0.0));
            let (gl, gr) = ((gl * 1024.0).round() as i32, (gr * 1024.0).round() as i32);
            for (lr, &x) in acc.chunks_exact_mut(2).zip(frame.iter()) {
                let v = i32::from(x) * g / (255 * 100);
                lr[0] += v * gl / 1024;
                lr[1] += v * gr / 1024;
            }
            any = true;
        }
        any.then(|| acc.map(|v| v.clamp(-32768, 32767) as i16))
    }

    pub fn speaking(&self, now: Instant) -> Vec<u16> {
        let mut v: Vec<u16> =
            self.speakers.iter().filter(|(_, s)| now.saturating_duration_since(s.heard) < Duration::from_millis(500)).map(|(id, _)| *id).collect();
        v.sort_unstable();
        v
    }
}

/// Starts the audio thread once; `log` gets device problems (never audio).
pub fn start(log: impl Fn(String) + Send + 'static) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("mp-voice".into()).spawn(move || audio::run(&log)) {
        STARTED.store(false, Ordering::Release);
        crate::toasts::push(crate::toasts::ToastKind::Warn, format!("Voice could not start: {e}"), Instant::now());
    }
}

/// Encodes one captured frame for sending (each frame carries its own codec state).
fn send_captured(enc: &mut AdpcmState, seq: &mut u16, pcm: &[i16; FRAME_SAMPLES]) {
    let data = encode_frame(enc, pcm);
    *seq = seq.wrapping_add(1);
    queue_outgoing(VoiceMsg { player_id: 0, frame_seq: *seq, gain: 255, codec: CODEC_IMA_ADPCM, data });
}

#[cfg(windows)]
mod audio {
    use super::*;
    use vicelink_mp_proto::voice::SAMPLE_RATE;
    use windows_sys::Win32::Media::Audio::{
        CALLBACK_NULL, HWAVEIN, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE, waveInAddBuffer,
        waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart, waveInUnprepareHeader, waveOutOpen,
        waveOutPrepareHeader, waveOutWrite,
    };

    /// The mic is open only while talking (plus a second), so Windows' "microphone in use"
    /// mark shows only then.
    const MIC_LINGER: Duration = Duration::from_secs(1);

    /// SAFETY: `ring` must stay put until [`close_mic`].
    unsafe fn open_mic(fmt: &WAVEFORMATEX, ring: &mut Ring<FRAME_SAMPLES>) -> Result<HWAVEIN, u32> {
        let mut h: HWAVEIN = std::ptr::null_mut();
        let r = unsafe { waveInOpen(&mut h, WAVE_MAPPER, fmt, 0, 0, CALLBACK_NULL) };
        if r != 0 {
            return Err(r);
        }
        for i in 0..BUFS {
            ring.hdrs[i].dwFlags = 0;
            unsafe {
                waveInPrepareHeader(h, &mut ring.hdrs[i], HDR);
                waveInAddBuffer(h, &mut ring.hdrs[i], HDR);
            }
        }
        unsafe { waveInStart(h) };
        Ok(h)
    }

    unsafe fn close_mic(h: HWAVEIN, ring: &mut Ring<FRAME_SAMPLES>) {
        unsafe {
            waveInReset(h);
            for i in 0..BUFS {
                waveInUnprepareHeader(h, &mut ring.hdrs[i], HDR);
            }
            waveInClose(h);
        }
    }

    const BUFS: usize = 4;
    const HDR: u32 = std::mem::size_of::<WAVEHDR>() as u32;

    fn format(channels: u16) -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: channels,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 2 * u32::from(channels),
            nBlockAlign: 2 * channels,
            wBitsPerSample: 16,
            cbSize: 0,
        }
    }

    /// Buffers stay at fixed heap addresses for the thread's life (winmm holds pointers to them).
    /// `N` samples per buffer: one frame mono (mic) or two interleaved (speakers).
    struct Ring<const N: usize> {
        data: Box<[[i16; N]; BUFS]>,
        hdrs: Box<[WAVEHDR; BUFS]>,
        queued: [bool; BUFS],
    }

    impl<const N: usize> Ring<N> {
        fn new() -> Self {
            let mut r = Self { data: Box::new([[0; N]; BUFS]), hdrs: Box::new(std::array::from_fn(|_| WAVEHDR::default())), queued: [false; BUFS] };
            for i in 0..BUFS {
                r.hdrs[i].lpData = r.data[i].as_mut_ptr().cast();
                r.hdrs[i].dwBufferLength = (N * 2) as u32;
            }
            r
        }
    }

    pub(super) fn run(log: &dyn Fn(String)) {
        let fmt = format(1);
        let out_fmt = format(2);
        let mut hin: HWAVEIN = std::ptr::null_mut();
        let mut hout: HWAVEOUT = std::ptr::null_mut();
        let mut cap = Ring::<FRAME_SAMPLES>::new();
        let mut play = Ring::<{ FRAME_SAMPLES * 2 }>::new();
        // SAFETY: the rings outlive the handles (this function never returns while they are open).
        unsafe {
            let r = waveOutOpen(&mut hout, WAVE_MAPPER, &out_fmt, 0, 0, CALLBACK_NULL);
            if r != 0 {
                hout = std::ptr::null_mut();
                log(format!("[voice] no audio output (waveOutOpen error {r}); others won't be heard"));
            } else {
                for i in 0..BUFS {
                    waveOutPrepareHeader(hout, &mut play.hdrs[i], HDR);
                }
            }
        }
        log(format!("[voice] audio thread up (speakers: {}, stereo {SAMPLE_RATE} Hz, pan up to {}); the mic opens only while you hold the talk key", !hout.is_null(), super::MAX_PAN));
        let mut enc = AdpcmState::default();
        let mut seq = 0u16;
        let mut was_talking = false;
        let mut quiet_since: Option<Instant> = None;
        let mut mic_failed_logged = false;
        // 0.20.0: a failed open is tried again on the next press of the talk key, not every
        // few ms while it is held.
        let mut mic_failed_this_press = false;
        loop {
            let now = Instant::now();
            let want = talking();
            if !want {
                mic_failed_this_press = false;
            }
            if want && hin.is_null() && !mic_failed_this_press {
                // SAFETY: `cap` lives as long as this function.
                match unsafe { open_mic(&fmt, &mut cap) } {
                    Ok(h) => {
                        hin = h;
                        mic_failed_logged = false;
                    }
                    Err(r) if !mic_failed_logged => {
                        mic_failed_logged = true;
                        mic_failed_this_press = true;
                        log(format!("[voice] no microphone (waveInOpen error {r}); you can still hear others; tried again on the next talk key press"));
                        crate::toasts::push(crate::toasts::ToastKind::Warn, "No microphone found", now);
                    }
                    Err(_) => mic_failed_this_press = true,
                }
            }
            if want {
                quiet_since = None;
            } else if !hin.is_null() && now.saturating_duration_since(*quiet_since.get_or_insert(now)) >= MIC_LINGER {
                // SAFETY: `hin` was opened on `cap`.
                unsafe { close_mic(hin, &mut cap) };
                hin = std::ptr::null_mut();
                quiet_since = None;
            }
            // Capture: hand finished buffers to the encoder while push-to-talk is held.
            if !hin.is_null() {
                for i in 0..BUFS {
                    if cap.hdrs[i].dwFlags & WHDR_DONE != 0 {
                        let t = talking();
                        if t && !was_talking {
                            enc = AdpcmState::default();
                        }
                        was_talking = t;
                        if t && cap.hdrs[i].dwBytesRecorded as usize == FRAME_SAMPLES * 2 {
                            send_captured(&mut enc, &mut seq, &cap.data[i]);
                        }
                        cap.hdrs[i].dwFlags &= !WHDR_DONE;
                        // SAFETY: header i is prepared and belongs to `hin`.
                        unsafe { waveInAddBuffer(hin, &mut cap.hdrs[i], HDR) };
                    }
                }
            }
            // Playback: keep up to three frames queued (60 ms).
            if !hout.is_null() {
                for i in 0..BUFS {
                    if play.queued[i] && play.hdrs[i].dwFlags & WHDR_DONE != 0 {
                        play.queued[i] = false;
                    }
                }
                while play.queued.iter().filter(|q| **q).count() < 3 {
                    let Some(i) = play.queued.iter().position(|q| !*q) else { break };
                    let frame = if enabled() {
                        let pans = PANS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
                        mixer().lock().unwrap_or_else(|e| e.into_inner()).mix(VOLUME.load(Ordering::Acquire), &pans, now)
                    } else {
                        None
                    };
                    let Some(frame) = frame else { break };
                    play.data[i] = frame;
                    play.hdrs[i].dwFlags &= !WHDR_DONE;
                    // SAFETY: header i is prepared for `hout` and not queued.
                    unsafe { waveOutWrite(hout, &mut play.hdrs[i], HDR) };
                    play.queued[i] = true;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(not(windows))]
mod audio {
    pub(super) fn run(log: &dyn Fn(String)) {
        log("[voice] audio needs Windows".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(v: i16) -> [i16; FRAME_SAMPLES] {
        [v; FRAME_SAMPLES]
    }

    #[test]
    fn mixer_primes_mixes_by_gain_and_drops_late_frames() {
        let t0 = Instant::now();
        let mut m = Mixer::default();
        let ahead = HashMap::new();
        m.push(1, 1, 255, tone(1000), t0);
        assert!(m.mix(100, &ahead, t0).is_none(), "waits for two frames");
        m.push(1, 2, 255, tone(1000), t0);
        m.push(2, 9, 128, tone(1000), t0);
        m.push(2, 10, 128, tone(1000), t0);
        m.push(2, 8, 128, tone(30000), t0); // late: ignored
        let f = m.mix(100, &ahead, t0).unwrap();
        assert_eq!((f[0], f[1]), (1000 + 501, 1000 + 501), "straight ahead: both ears alike");
        assert_eq!(m.mix(200, &ahead, t0).unwrap()[0], 2000 + 1003);
        assert!(m.mix(100, &ahead, t0).is_none(), "both queues empty again");
        assert_eq!(m.speaking(t0), vec![1, 2]);
        assert!(m.speaking(t0 + Duration::from_secs(1)).is_empty());
        // Loud frames clip instead of wrapping.
        for s in 20..23 {
            m.push(3, s, 255, tone(30000), t0);
            m.push(4, s, 255, tone(30000), t0);
        }
        assert_eq!(m.mix(100, &ahead, t0).unwrap()[0], 32767);
    }

    #[test]
    fn voices_come_from_their_side_but_never_leave_one_ear() {
        let t0 = Instant::now();
        // Camera at the origin looking north (+y): east (+x) is right, west is left.
        let (cam, north) = ([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        assert!(pan_for(cam, north, [10.0, 0.0, 0.0]) > 0.99);
        assert!(pan_for(cam, north, [-10.0, 0.0, 0.0]) < -0.99);
        assert!(pan_for(cam, north, [0.0, 10.0, 0.0]).abs() < 1e-6);
        let mut m = Mixer::default();
        m.push(1, 1, 255, tone(1000), t0);
        m.push(1, 2, 255, tone(1000), t0);
        let f = m.mix(100, &HashMap::from([(1, 1.0)]), t0).unwrap();
        assert!(f[1] > f[0] && f[0] > 0, "right louder, left still hears it: {} {}", f[0], f[1]);
    }

    #[test]
    fn captured_frames_queue_with_rising_seq_and_cap() {
        while take_outgoing().is_some() {}
        let (mut enc, mut seq) = (AdpcmState::default(), 0u16);
        for _ in 0..12 {
            send_captured(&mut enc, &mut seq, &tone(500));
        }
        let first = take_outgoing().unwrap();
        assert_eq!(first.frame_seq, 5, "oldest dropped past {MAX_QUEUED}");
        assert!(decode_frame(&first.data).is_some());
        while take_outgoing().is_some() {}
    }
}

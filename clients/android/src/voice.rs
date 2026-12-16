//! Live's spoken replies: `voice_out` (PCM16 24 kHz mono) played through
//! AAudio as a voice call (`VoiceCommunication`), so the microphone's echo
//! canceller, which runs on the call source, takes the reply back out of
//! what the phone hears.
//!
//! One thread owns the stream and writes 20 ms at a time, so a barge-in
//! ([`Player::flush`]) cuts the reply within one write.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

pub const RATE: u32 = 24_000;
/// Frames per write: 20 ms.
const CHUNK: usize = RATE as usize / 50;

enum Msg {
    Pcm(Vec<i16>),
    /// Drop everything queued and what the stream still holds (barge-in, Stop).
    Flush,
}

pub struct Player {
    tx: Sender<Msg>,
    played: Arc<AtomicU64>,
}

impl Player {
    /// Opens the output stream on its own thread. Errors (no audio device)
    /// end the thread; `play` then does nothing.
    pub fn start() -> Player {
        let (tx, rx) = mpsc::channel();
        let played = Arc::new(AtomicU64::new(0));
        let counter = played.clone();
        thread::Builder::new()
            .name("freefall-voice".into())
            .spawn(move || {
                if let Err(e) = run(rx, &counter) {
                    log::warn!("freefall: voice out: {e}");
                }
            })
            .expect("spawn the voice thread");
        Player { tx, played }
    }

    pub fn play(&self, pcm: Vec<i16>) {
        let _ = self.tx.send(Msg::Pcm(pcm));
    }

    pub fn flush(&self) {
        let _ = self.tx.send(Msg::Flush);
    }

    /// Samples written to the speaker so far.
    pub fn played(&self) -> u64 {
        self.played.load(Ordering::Relaxed)
    }
}

/// `voice_out` payload bytes (little-endian PCM16) as samples.
pub fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

/// What is left to play: chunks in order, emptied by a flush.
#[derive(Default)]
struct Queue(VecDeque<i16>);

impl Queue {
    fn take(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Pcm(pcm) => self.0.extend(pcm),
            Msg::Flush => {
                self.0.clear();
                return true;
            }
        }
        false
    }

    fn next_chunk(&mut self) -> Vec<i16> {
        let n = self.0.len().min(CHUNK);
        self.0.drain(..n).collect()
    }
}

fn run(rx: Receiver<Msg>, played: &AtomicU64) -> Result<(), String> {
    let out = Output::open()?;
    let mut q = Queue::default();
    loop {
        // Idle: wait for a reply. Playing: only look for news between writes.
        let msg = if q.0.is_empty() {
            match rx.recv_timeout(Duration::from_secs(3600)) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        } else {
            rx.try_recv().ok()
        };
        let mut flushed = msg.is_some_and(|m| q.take(m));
        while let Ok(m) = rx.try_recv() {
            flushed |= q.take(m);
        }
        if flushed {
            out.flush();
        }
        let chunk = q.next_chunk();
        if !chunk.is_empty() {
            out.write(&chunk)?;
            played.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
    }
}

/// AAudio's C API (libaaudio.so, API 26), bound at run time.
#[cfg(target_os = "android")]
mod aaudio {
    use std::ffi::{CStr, c_void};

    pub type Builder = c_void;
    pub type Stream = c_void;
    pub const DIRECTION_OUTPUT: i32 = 0;
    pub const FORMAT_PCM_I16: i32 = 1;
    pub const USAGE_VOICE_COMMUNICATION: i32 = 2;
    pub const CONTENT_TYPE_SPEECH: i32 = 1;

    type SetI32 = unsafe extern "C" fn(*mut Builder, i32);
    type OnStream = unsafe extern "C" fn(*mut Stream) -> i32;

    pub struct Api {
        pub create_builder: unsafe extern "C" fn(*mut *mut Builder) -> i32,
        pub set_direction: SetI32,
        pub set_format: SetI32,
        pub set_channel_count: SetI32,
        pub set_sample_rate: SetI32,
        /// API 28: None on Android 8, where the stream plays as media.
        pub set_usage: Option<SetI32>,
        pub set_content_type: Option<SetI32>,
        pub open_stream: unsafe extern "C" fn(*mut Builder, *mut *mut Stream) -> i32,
        pub delete_builder: unsafe extern "C" fn(*mut Builder) -> i32,
        pub request_start: OnStream,
        pub request_pause: OnStream,
        pub request_flush: OnStream,
        pub close: OnStream,
        pub write: unsafe extern "C" fn(*mut Stream, *const c_void, i32, i64) -> i32,
    }

    impl Api {
        pub fn load() -> Result<Api, String> {
            // SAFETY: a system library; every symbol is checked for null and
            // cast to the signature AAudio's header gives it.
            unsafe {
                let lib = libc::dlopen(c"libaaudio.so".as_ptr(), libc::RTLD_NOW);
                if lib.is_null() {
                    return Err("no libaaudio.so".into());
                }
                let sym = |name: &CStr| {
                    let f = libc::dlsym(lib, name.as_ptr());
                    (!f.is_null()).then_some(f)
                };
                macro_rules! need {
                    ($name:literal) => {
                        std::mem::transmute(sym($name).ok_or(concat!("AAudio has no ", stringify!($name)))?)
                    };
                }
                macro_rules! maybe {
                    ($name:literal) => {
                        sym($name).map(|f| std::mem::transmute::<*mut c_void, SetI32>(f))
                    };
                }
                Ok(Api {
                    create_builder: need!(c"AAudio_createStreamBuilder"),
                    set_direction: need!(c"AAudioStreamBuilder_setDirection"),
                    set_format: need!(c"AAudioStreamBuilder_setFormat"),
                    set_channel_count: need!(c"AAudioStreamBuilder_setChannelCount"),
                    set_sample_rate: need!(c"AAudioStreamBuilder_setSampleRate"),
                    set_usage: maybe!(c"AAudioStreamBuilder_setUsage"),
                    set_content_type: maybe!(c"AAudioStreamBuilder_setContentType"),
                    open_stream: need!(c"AAudioStreamBuilder_openStream"),
                    delete_builder: need!(c"AAudioStreamBuilder_delete"),
                    request_start: need!(c"AAudioStream_requestStart"),
                    request_pause: need!(c"AAudioStream_requestPause"),
                    request_flush: need!(c"AAudioStream_requestFlush"),
                    close: need!(c"AAudioStream_close"),
                    write: need!(c"AAudioStream_write"),
                })
            }
        }
    }
}

#[cfg(target_os = "android")]
struct Output {
    api: aaudio::Api,
    stream: *mut aaudio::Stream,
}

#[cfg(target_os = "android")]
impl Output {
    fn open() -> Result<Output, String> {
        let api = aaudio::Api::load()?;
        let check = |what: &str, r: i32| {
            if r < 0 {
                Err(format!("AAudio {what}: error {r}"))
            } else {
                Ok(())
            }
        };
        // SAFETY: AAudio used as documented: the builder lives until deleted
        // below, the stream until `Drop`.
        unsafe {
            let mut b = std::ptr::null_mut();
            check("builder", (api.create_builder)(&mut b))?;
            (api.set_direction)(b, aaudio::DIRECTION_OUTPUT);
            (api.set_format)(b, aaudio::FORMAT_PCM_I16);
            (api.set_channel_count)(b, 1);
            (api.set_sample_rate)(b, RATE as i32);
            // Routed like a call, so the microphone's echo canceller hears it.
            if let Some(f) = api.set_usage {
                f(b, aaudio::USAGE_VOICE_COMMUNICATION);
            }
            if let Some(f) = api.set_content_type {
                f(b, aaudio::CONTENT_TYPE_SPEECH);
            }
            let mut stream = std::ptr::null_mut();
            let opened = (api.open_stream)(b, &mut stream);
            (api.delete_builder)(b);
            check("open", opened)?;
            let out = Output { api, stream };
            check("start", (out.api.request_start)(stream))?;
            Ok(out)
        }
    }

    fn write(&self, pcm: &[i16]) -> Result<(), String> {
        let mut at = 0;
        while at < pcm.len() {
            let left = &pcm[at..];
            // SAFETY: `left` holds `left.len()` mono i16 frames, the stream's format.
            let n = unsafe { (self.api.write)(self.stream, left.as_ptr().cast(), left.len() as i32, 200_000_000) };
            if n < 0 {
                return Err(format!("AAudio write: error {n}"));
            }
            at += n as usize;
        }
        Ok(())
    }

    /// AAudio flushes only a paused stream.
    fn flush(&self) {
        // SAFETY: the stream is open until `Drop`.
        unsafe {
            (self.api.request_pause)(self.stream);
            (self.api.request_flush)(self.stream);
            (self.api.request_start)(self.stream);
        }
    }
}

#[cfg(target_os = "android")]
impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: closed once, here.
        unsafe { (self.api.close)(self.stream) };
    }
}

/// Off Android (host tests): a speaker that plays in real time, silently.
#[cfg(not(target_os = "android"))]
struct Output;

#[cfg(not(target_os = "android"))]
impl Output {
    fn open() -> Result<Output, String> {
        Ok(Output)
    }
    fn write(&self, pcm: &[i16]) -> Result<(), String> {
        thread::sleep(Duration::from_micros(pcm.len() as u64 * 1_000_000 / RATE as u64));
        Ok(())
    }
    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_little_endian_samples() {
        assert_eq!(samples(&[1, 0, 0xff, 0xff, 7]), vec![1, -1]);
    }

    #[test]
    fn a_flush_drops_what_is_queued() {
        let mut q = Queue::default();
        q.take(Msg::Pcm(vec![1; CHUNK + 5]));
        assert_eq!(q.next_chunk().len(), CHUNK);
        assert!(q.take(Msg::Flush));
        assert!(q.next_chunk().is_empty());
    }

    #[test]
    fn plays_in_real_time_and_a_flush_cuts_it() {
        let p = Player::start();
        p.play(vec![0; RATE as usize]); // one second
        thread::sleep(Duration::from_millis(150));
        p.flush();
        thread::sleep(Duration::from_millis(100));
        let n = p.played();
        assert!(n > 0 && n < RATE as u64 / 2, "{n}");
        thread::sleep(Duration::from_millis(100));
        assert_eq!(p.played(), n, "nothing plays after the flush");
    }
}

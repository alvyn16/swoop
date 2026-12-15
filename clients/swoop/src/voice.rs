//! Voice input (slice 5): capture one dictated phrase and hand it to the
//! brain as an utterance.
//!
//! The split is the wire contract's: the client owns the microphone, the
//! brain owns transcription. Audio goes out as binary `AudioIn` media
//! frames (PCM16, 24 kHz, mono), buffered brain-side until
//! `input.audio.end`; whatever STT the brain is configured with
//! (`whisper-local` server, on-device models, cloud) transcribes it and
//! starts a task from the transcript. This client runs that session in
//! dry-run: the dictated task is planned and reported, nothing is posted.
//!
//! Capture is `pw-record` (PipeWire, ships with Omarchy) at 24 kHz mono.
//! One-shot `swoop voice --seconds N` records a fixed hold; the press/release
//! pair is `voice-start` (spawn the recorder detached, remember its pid in
//! the runtime dir) and `voice-stop` (signal it, parse, send). Bind them to
//! a Hyprland key pair, e.g. in Lua config:
//!
//! ```lua
//! hl.bind("SUPER+SHIFT+V", function() hl.dispatch(hl.dsp.exec_cmd("swoop voice-start")) end)
//! hl.bind("SUPER+SHIFT+V", function() hl.dispatch(hl.dsp.exec_cmd("swoop voice-stop")) end, { release = true })
//! ```
//!
//! `--wav FILE` feeds a recorded utterance through the identical send path,
//! which is how the verify scripts prove it without a human speaking on cue.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::{Client, ClientConfig};
use freefall_client_core::transport::WsTransport;

/// The wire rate for AudioIn media frames (see core `MediaKind::AudioIn`).
pub const WIRE_RATE: u32 = 24_000;
const CHUNK_BYTES: usize = 32 * 1024;

/// Parse a PCM16 WAV (mono or multi-channel; channel 0 is taken) into
/// samples and its rate. Anything else is refused plainly.
pub fn parse_wav(bytes: &[u8]) -> Result<(Vec<i16>, u32), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut pos = 12usize;
    let mut fmt: Option<&[u8]> = None;
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let start = pos + 8;
        let end = (start + size).min(bytes.len());
        match id {
            b"fmt " => fmt = Some(&bytes[start..end.max(start)]),
            b"data" => {
                data = Some(&bytes[start..end.max(start)]);
                break;
            }
            _ => {}
        }
        pos = start + size + (size % 2);
    }
    let fmt = fmt.ok_or("WAV has no fmt chunk")?;
    if fmt.len() < 16 {
        return Err("WAV fmt chunk too short".into());
    }
    let format = u16::from_le_bytes(fmt[0..2].try_into().unwrap());
    let channels = u16::from_le_bytes(fmt[2..4].try_into().unwrap()).max(1) as usize;
    let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap());
    let bits = u16::from_le_bytes(fmt[14..16].try_into().unwrap());
    if format != 1 || bits != 16 {
        return Err(format!("only PCM16 WAV is supported (format {format}, {bits} bits)"));
    }
    if rate == 0 {
        return Err("WAV reports a zero sample rate".into());
    }
    let data = data.ok_or("WAV has no data chunk")?;
    let mut samples = Vec::with_capacity(data.len() / 2 / channels);
    for frame in data.chunks_exact(2 * channels) {
        samples.push(i16::from_le_bytes(frame[0..2].try_into().unwrap()));
    }
    Ok((samples, rate))
}

/// Linear resample to the wire rate. Speech at 16 kHz upsampled this way is
/// well within what Whisper needs; long files are short utterances anyway.
pub fn resample(samples: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || from == 0 || to == 0 || samples.is_empty() {
        return samples.to_vec();
    }
    let ratio = f64::from(from) / f64::from(to);
    let out_len = ((samples.len() as f64 / ratio).round() as usize).max(1);
    let last = samples.len() - 1;
    (0..out_len)
        .map(|i| {
            let src = i as f64 * ratio;
            let j = src.floor() as usize;
            let frac = src - j as f64;
            let a = f64::from(samples[j.min(last)]);
            let b = f64::from(samples[(j + 1).min(last)]);
            (a + (b - a) * frac).round() as i16
        })
        .collect()
}

/// Spawn pw-record writing its WAV to `path` (from `source` when given).
fn spawn_recorder(path: &std::path::Path, source: Option<&str>) -> Result<std::process::Child, String> {
    let _ = std::fs::remove_file(path);
    let mut cmd = std::process::Command::new("pw-record");
    cmd.args(["--rate", &WIRE_RATE.to_string(), "--channels", "1", "--format", "s16"]);
    if let Some(src) = source {
        cmd.args(["--target", src]);
    }
    cmd.arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run pw-record ({e}): install PipeWire (Omarchy ships it)"))
}

/// Record `seconds` from the default PipeWire source via pw-record, stop it
/// (SIGTERM lets pw-record finalise the WAV), and parse the result.
fn capture_live(seconds: u64) -> Result<(Vec<i16>, u32), String> {
    let path = std::env::temp_dir().join(format!("swoop-voice-{}.wav", std::process::id()));
    let mut child = spawn_recorder(&path, None)?;
    std::thread::sleep(Duration::from_secs(seconds));
    crate::overlay::terminate(child.id());
    let _ = child.wait();
    let bytes = std::fs::read(&path)
        .map_err(|e| format!("pw-record produced no audio at {}: {e}", path.display()))?;
    let _ = std::fs::remove_file(&path);
    parse_wav(&bytes)
}

// --------------------------------------------------------------- push-to-talk

/// (pidfile, wavfile) for push-to-talk state in `dir`.
fn state_paths(dir: &std::path::Path) -> (PathBuf, PathBuf) {
    (dir.join("swoop-voice.pid"), dir.join("swoop-voice.wav"))
}

fn runtime_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    std::env::temp_dir().join(format!(
        "swoop-voice-{}",
        std::env::var("USER").unwrap_or_default()
    ))
}

fn pid_alive(pid: u32) -> bool {
    pid != 0 && std::path::Path::new(&format!("/proc/{pid}")).exists()
}

fn read_pid_file(path: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Press half of push-to-talk: start the recorder detached and remember it.
/// A second press while recording is a no-op (the bind pair can race).
fn start_recording(source: Option<&str>) -> Result<u32, String> {
    let (pidfile, wav) = state_paths(&runtime_dir());
    if let Some(pid) = read_pid_file(&pidfile) {
        if pid_alive(pid) {
            return Ok(pid);
        }
    }
    let _ = std::fs::remove_file(&pidfile);
    if let Some(parent) = wav.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let child = spawn_recorder(&wav, source)?;
    let pid = child.id();
    // Detached on purpose: dropping the handle does not kill the child, and
    // voice-stop (a later process) owns its lifetime from here.
    drop(child);
    // Catch an immediate pw-record death (bad source name) here, where the
    // key press can still report it, not at release time.
    for _ in 0..6 {
        if !pid_alive(pid) {
            let _ = std::fs::remove_file(&wav);
            return Err("pw-record exited immediately (unknown --source?)".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::write(&pidfile, format!("{pid}\n"))
        .map_err(|e| format!("cannot write {}: {e}", pidfile.display()))?;
    Ok(pid)
}

/// Release half: stop the recorder, collect its WAV, clear the state.
fn stop_recording() -> Result<(Vec<i16>, u32), String> {
    let (pidfile, wav) = state_paths(&runtime_dir());
    let Some(pid) = read_pid_file(&pidfile) else {
        return Err("not recording (voice-stop without voice-start)".into());
    };
    let _ = std::fs::remove_file(&pidfile);
    if pid_alive(pid) {
        crate::overlay::terminate(pid);
        for _ in 0..40 {
            if !pid_alive(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let bytes = std::fs::read(&wav)
        .map_err(|e| format!("recorded audio missing at {}: {e}", wav.display()))?;
    let _ = std::fs::remove_file(&wav);
    parse_wav(&bytes)
}

enum Source {
    Live(u64),
    Wav(PathBuf),
}

fn run_voice(brain: &str, source: Source) -> Result<(), String> {
    let (samples, rate, what) = match &source {
        Source::Wav(p) => {
            let bytes = std::fs::read(p)
                .map_err(|e| format!("cannot read {}: {e}", p.display()))?;
            let (s, r) = parse_wav(&bytes)?;
            (s, r, format!("{} (wav)", p.display()))
        }
        Source::Live(secs) => {
            eprintln!("voice: recording {secs}s, speak now…");
            let (s, r) = capture_live(*secs)?;
            (s, r, "microphone".to_string())
        }
    };
    send_utterance(brain, &samples, rate, &what)
}

/// Resample, connect, send one utterance, and report its task to the end.
fn send_utterance(brain: &str, samples: &[i16], rate: u32, what: &str) -> Result<(), String> {
    let pcm = resample(samples, rate, WIRE_RATE);
    let secs = pcm.len() as f64 / WIRE_RATE as f64;
    eprintln!(
        "voice: captured {secs:.1}s from {what} at {rate} Hz; sending as one utterance"
    );
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();

    let backends = crate::backends(None, None, None)?;
    let mut cfg = ClientConfig::new(crate::CLIENT_NAME);
    cfg.mode = Mode::DryRun;
    let t = WsTransport::connect(brain, Duration::from_secs(5))?;
    let mut c = Client::new(cfg, t, backends);
    let created = c.start(Duration::from_secs(5))?;
    println!("session {} with {}", created.session, created.brain);
    // One frame of context for the planner, as a typed task would have.
    c.capture_once()?;

    for (i, chunk) in bytes.chunks(CHUNK_BYTES).enumerate() {
        c.send_audio_chunk(chunk, i as u32 + 1)?;
    }
    c.send_audio_end()?;
    eprintln!("voice: utterance sent; waiting for the transcript's task…");

    let started = Instant::now();
    let mut last_frame = Instant::now();
    loop {
        if started.elapsed() > Duration::from_secs(60) {
            return Err("timed out waiting for the dictated task".into());
        }
        match c.pump(Duration::from_millis(100))? {
            Some(BrainEvent::TaskUpdated(t)) => {
                println!("task {}: {}", t.state, t.title);
                if t.state == "done" {
                    return Ok(());
                }
                if t.state == "stopped" {
                    return Err("the dictated task was stopped".into());
                }
            }
            Some(BrainEvent::Say(s)) => println!("say: {}", s.text),
            Some(BrainEvent::Label(l)) => println!("label: {}", l.label),
            Some(BrainEvent::Error(e)) => {
                return Err(format!("brain error {}: {}", e.code, e.message));
            }
            Some(BrainEvent::Other(kind)) => eprintln!("voice: event {kind}"),
            Some(_) | None => {}
        }
        if last_frame.elapsed() >= Duration::from_secs(1) {
            let _ = c.capture_once();
            last_frame = Instant::now();
        }
    }
}

/// `swoop voice [--brain URL] [--wav FILE | --seconds N]`.
pub fn main_voice(args: &[String]) -> i32 {
    let mut brain = freefall_client_core::protocol::DEFAULT_BRAIN_URL.to_string();
    let mut wav: Option<PathBuf> = None;
    let mut seconds: u64 = 3;
    let mut seconds_given = false;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--brain" => match it.next() {
                Some(v) => brain = v.clone(),
                None => {
                    eprintln!("--brain needs a URL");
                    return 2;
                }
            },
            "--wav" => match it.next() {
                Some(v) => wav = Some(PathBuf::from(v)),
                None => {
                    eprintln!("--wav needs a file");
                    return 2;
                }
            },
            "--seconds" => match it.next().and_then(|v| v.parse().ok()) {
                Some(v) if v >= 1 => {
                    seconds = v;
                    seconds_given = true;
                }
                _ => {
                    eprintln!("--seconds needs a positive number");
                    return 2;
                }
            },
            "--help" | "-h" => {
                eprintln!("usage: swoop voice [--brain URL] [--wav FILE | --seconds N]");
                return 2;
            }
            other => {
                eprintln!("unknown argument {other}\nusage: swoop voice [--brain URL] [--wav FILE | --seconds N]");
                return 2;
            }
        }
    }
    if wav.is_some() && seconds_given {
        eprintln!("--wav and --seconds are alternatives: a file, or the live microphone");
        return 2;
    }
    let source = match wav {
        Some(p) => Source::Wav(p),
        None => Source::Live(seconds),
    };
    match run_voice(&brain, source) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// `swoop voice-start [--source NAME]`: press half of push-to-talk.
/// Exits as soon as the recorder is running; `voice-stop` finishes it.
pub fn main_voice_start(args: &[String]) -> i32 {
    let mut source: Option<String> = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--source" => match it.next() {
                Some(v) => source = Some(v.clone()),
                None => {
                    eprintln!("--source needs a PipeWire source name");
                    return 2;
                }
            },
            "--help" | "-h" => {
                eprintln!("usage: swoop voice-start [--source NAME]");
                return 2;
            }
            other => {
                eprintln!("unknown argument {other}\nusage: swoop voice-start [--source NAME]");
                return 2;
            }
        }
    }
    match start_recording(source.as_deref()) {
        Ok(pid) => {
            eprintln!("voice: recording (pid {pid})");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// `swoop voice-stop [--brain URL]`: release half of push-to-talk. Stops
/// the recorder and sends the utterance like `swoop voice` does.
pub fn main_voice_stop(args: &[String]) -> i32 {
    let mut brain = freefall_client_core::protocol::DEFAULT_BRAIN_URL.to_string();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--brain" => match it.next() {
                Some(v) => brain = v.clone(),
                None => {
                    eprintln!("--brain needs a URL");
                    return 2;
                }
            },
            "--help" | "-h" => {
                eprintln!("usage: swoop voice-stop [--brain URL]");
                return 2;
            }
            other => {
                eprintln!("unknown argument {other}\nusage: swoop voice-stop [--brain URL]");
                return 2;
            }
        }
    }
    let (samples, rate) = match stop_recording() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    match send_utterance(&brain, &samples, rate, "microphone (push-to-talk)") {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_bytes(samples: &[i16], rate: u32, channels: u16) -> Vec<u8> {
        // Interleave by repeating the sample across channels (tests use 1-2).
        let mut data = Vec::new();
        for s in samples {
            for _ in 0..channels {
                data.extend_from_slice(&s.to_le_bytes());
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        out.extend_from_slice(&(2 * channels).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn parses_pcm_wav_mono_and_stereo() {
        let (s, r) = parse_wav(&wav_bytes(&[100, -200, 300], 16_000, 1)).unwrap();
        assert_eq!((s, r), (vec![100, -200, 300], 16_000));
        let (s, _) = parse_wav(&wav_bytes(&[7, 8], 24_000, 2)).unwrap();
        assert_eq!(s, vec![7, 8], "channel 0 only");
    }

    #[test]
    fn refuses_non_wav_and_non_pcm() {
        assert!(parse_wav(b"not a wav file at all").is_err());
        let mut bad = wav_bytes(&[1], 16_000, 1);
        bad[20] = 3; // float format tag
        assert!(parse_wav(&bad).is_err());
    }

    #[test]
    fn push_to_talk_state_paths_are_stable() {
        let (pid, wav) = state_paths(std::path::Path::new("/run/user/1000"));
        assert_eq!(pid, std::path::Path::new("/run/user/1000/swoop-voice.pid"));
        assert_eq!(wav, std::path::Path::new("/run/user/1000/swoop-voice.wav"));
    }

    #[test]
    fn pid_file_roundtrip_and_liveness() {
        let dir = std::env::temp_dir().join(format!("swoop-voice-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (pidfile, _) = state_paths(&dir);
        assert_eq!(read_pid_file(&pidfile), None);
        std::fs::write(&pidfile, "4242\n").unwrap();
        assert_eq!(read_pid_file(&pidfile), Some(4242));
        std::fs::write(&pidfile, "garbage").unwrap();
        assert_eq!(read_pid_file(&pidfile), None);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(pid_alive(1));
        assert!(!pid_alive(99_999_999));
        assert!(!pid_alive(0));
    }

    #[test]
    fn resample_identity_and_upsample() {
        assert_eq!(resample(&[1, 2, 3], 24_000, 24_000), vec![1, 2, 3]);
        // 16 kHz -> 24 kHz stretches by 1.5x.
        assert_eq!(resample(&[0, 100, 0], 16_000, 24_000).len(), 5);
        assert!(resample(&[], 16_000, 24_000).is_empty());
    }
}

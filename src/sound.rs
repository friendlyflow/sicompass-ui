//! Sound for a canvas: clips read once, voices mixed here, one SDL stream out.
//!
//! A clip is decoded and resampled to the output's rate as the canvas opens, so a
//! frame only says which clip to play on which voice. SDL asks for samples on its own
//! thread, from a [`Mixer`] behind a mutex, so a slow frame never makes the sound
//! stutter. With no audio device a canvas plays silent, the way a video does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use sicompass_sdk::canvas::{MAX_VOICES, SoundOp};

/// What the mixer puts out: interleaved stereo at this rate.
pub const RATE: u32 = 48_000;

/// A clip ready to play: stereo at [`RATE`], interleaved.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub samples: Vec<f32>,
}

impl Clip {
    /// How many stereo frames it has.
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }
}

/// Read a WAV file: PCM, 8 or 16 bit, mono or stereo, any rate.
pub fn parse_wav(bytes: &[u8]) -> Result<Clip, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut at = 12;
    let mut format: Option<(u16, u16, u32, u16)> = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]])
            as usize;
        let body = at + 8;
        let end = body.saturating_add(size).min(bytes.len());
        match id {
            b"fmt " if end - body >= 16 => {
                let u16_at = |i: usize| u16::from_le_bytes([bytes[body + i], bytes[body + i + 1]]);
                let rate = u32::from_le_bytes([
                    bytes[body + 4],
                    bytes[body + 5],
                    bytes[body + 6],
                    bytes[body + 7],
                ]);
                format = Some((u16_at(0), u16_at(2), rate, u16_at(14)));
            }
            b"data" => {
                let Some((tag, channels, rate, bits)) = format else {
                    return Err("the data comes before the format".into());
                };
                // 1 is PCM, 0xFFFE an extensible header, which holds PCM in what
                // anything writes for 8 and 16 bit.
                if tag != 1 && tag != 0xFFFE {
                    return Err(format!("format {tag} is not PCM"));
                }
                let data = &bytes[body..end];
                let samples: Vec<i16> = match bits {
                    16 => data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&b| i16::from_le_bytes(b))
                        .collect(),
                    8 => data.iter().map(|&b| (i16::from(b) - 128) << 8).collect(),
                    _ => return Err(format!("{bits} bit samples")),
                };
                return pcm(rate, channels.min(255) as u8, &samples);
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        at = body + size + (size & 1);
    }
    Err("no sound in it".into())
}

/// Samples as a clip: `channels` (1 or 2) interleaved at `rate`.
pub fn pcm(rate: u32, channels: u8, samples: &[i16]) -> Result<Clip, String> {
    if !(1..=2).contains(&channels) {
        return Err(format!("{channels} channels"));
    }
    if rate == 0 {
        return Err("a rate of 0".into());
    }
    let channels = usize::from(channels);
    let stereo: Vec<[f32; 2]> = samples
        .chunks_exact(channels)
        .map(|frame| {
            let l = f32::from(frame[0]) / 32768.0;
            let r = f32::from(frame[channels - 1]) / 32768.0;
            [l, r]
        })
        .collect();
    Ok(Clip {
        samples: resample(&stereo, rate, RATE)
            .into_iter()
            .flatten()
            .collect(),
    })
}

/// From `from` Hz to `to` Hz, by straight lines between samples: plenty for game
/// sounds, and nothing to configure.
fn resample(input: &[[f32; 2]], from: u32, to: u32) -> Vec<[f32; 2]> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let len = (input.len() as u64 * u64::from(to) / u64::from(from)).max(1) as usize;
    let step = f64::from(from) / f64::from(to);
    (0..len)
        .map(|i| {
            let at = i as f64 * step;
            let j = at as usize;
            let t = (at - j as f64) as f32;
            let a = input[j.min(input.len() - 1)];
            let b = input[(j + 1).min(input.len() - 1)];
            [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
        })
        .collect()
}

/// One sound playing.
#[derive(Debug, Clone)]
struct Voice {
    clip: Arc<Clip>,
    /// The next stereo frame of it.
    at: usize,
    left: f32,
    right: f32,
    looped: bool,
}

/// What `gain` and `pan` make of each side. Equal power: a sound moving across
/// keeps its loudness in the middle.
fn sides(gain: f32, pan: f32) -> (f32, f32) {
    let gain = if gain.is_finite() {
        gain.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let pan = if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
    (gain * angle.cos(), gain * angle.sin())
}

/// The clips and what plays.
#[derive(Debug)]
pub struct Mixer {
    clips: HashMap<u16, Arc<Clip>>,
    voices: Vec<Option<Voice>>,
}

/// No clips, and every voice free. Not derived: that would leave it no voices.
impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        Mixer {
            clips: HashMap::new(),
            voices: vec![None; usize::from(MAX_VOICES)],
        }
    }

    pub fn add_clip(&mut self, id: u16, clip: Clip) {
        self.clips.insert(id, Arc::new(clip));
    }

    pub fn apply(&mut self, op: &SoundOp) {
        match *op {
            SoundOp::Play {
                clip,
                voice,
                gain,
                pan,
                looped,
            } => {
                let (Some(clip), Some(slot)) = (
                    self.clips.get(&clip),
                    self.voices.get_mut(usize::from(voice)),
                ) else {
                    return;
                };
                let (left, right) = sides(gain, pan);
                *slot = Some(Voice {
                    clip: Arc::clone(clip),
                    at: 0,
                    left,
                    right,
                    looped,
                });
            }
            SoundOp::Set { voice, gain, pan } => {
                if let Some(Some(v)) = self.voices.get_mut(usize::from(voice)) {
                    (v.left, v.right) = sides(gain, pan);
                }
            }
            SoundOp::Stop { voice } => {
                if let Some(slot) = self.voices.get_mut(usize::from(voice)) {
                    *slot = None;
                }
            }
            SoundOp::StopAll => self.stop_all(),
        }
    }

    pub fn stop_all(&mut self) {
        self.voices.iter_mut().for_each(|v| *v = None);
    }

    /// Whether anything plays.
    pub fn playing(&self) -> bool {
        self.voices.iter().any(Option::is_some)
    }

    /// Fill `out` (interleaved stereo) with what plays, and move on. Louder than
    /// full is clipped, not wrapped.
    pub fn mix(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        for slot in &mut self.voices {
            let Some(v) = slot else { continue };
            let frames = v.clip.frames();
            if frames == 0 {
                *slot = None;
                continue;
            }
            for pair in out.as_chunks_mut::<2>().0 {
                if v.at >= frames {
                    if !v.looped {
                        break;
                    }
                    v.at = 0;
                }
                pair[0] += v.clip.samples[2 * v.at] * v.left;
                pair[1] += v.clip.samples[2 * v.at + 1] * v.right;
                v.at += 1;
            }
            if v.at >= frames && !v.looped {
                *slot = None;
            }
        }
        out.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
    }
}

/// Feeds SDL from the mixer, on SDL's thread.
struct Feed(Arc<Mutex<Mixer>>);

impl sdl3::audio::AudioCallback<f32> for Feed {
    fn callback(&mut self, stream: &mut sdl3::audio::AudioStream, requested: i32) {
        let mut out = vec![0.0_f32; requested.max(0) as usize & !1];
        if let Ok(mut mixer) = self.0.lock() {
            mixer.mix(&mut out);
        }
        let _ = stream.put_data_f32(&out);
    }
}

/// A canvas's sound: the mixer, and the device it plays on if there is one.
pub struct Sound {
    mixer: Arc<Mutex<Mixer>>,
    _out: Option<sdl3::audio::AudioStreamWithCallback<Feed>>,
}

impl Sound {
    /// Sound through `sdl`'s default playback device. Without one (or with no `sdl`,
    /// in a test) the mixer still takes every op and nothing is heard.
    pub fn open(sdl: Option<&sdl3::Sdl>, mixer: Mixer) -> Sound {
        let mixer = Arc::new(Mutex::new(mixer));
        let out = sdl.and_then(|sdl| {
            let audio = sdl.audio().ok()?;
            let spec = sdl3::audio::AudioSpec {
                freq: Some(RATE as i32),
                channels: Some(2),
                format: Some(sdl3::audio::AudioFormat::f32_sys()),
            };
            let out = audio
                .open_playback_stream(&spec, Feed(Arc::clone(&mixer)))
                .map_err(|e| tracing::warn!("canvas sound: no audio device: {e}"))
                .ok()?;
            out.resume().ok()?;
            Some(out)
        });
        Sound { mixer, _out: out }
    }

    pub fn apply(&self, ops: &[SoundOp]) {
        if ops.is_empty() {
            return;
        }
        if let Ok(mut mixer) = self.mixer.lock() {
            ops.iter().for_each(|op| mixer.apply(op));
        }
    }

    pub fn stop_all(&self) {
        if let Ok(mut mixer) = self.mixer.lock() {
            mixer.stop_all();
        }
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV file of 16 bit samples.
    fn wav(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        // A chunk the reader must step over, of odd length.
        out.extend_from_slice(b"LIST");
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&[1, 2, 3, 0]);
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn a_wav_at_the_output_rate_is_read_as_it_is() {
        let clip = parse_wav(&wav(RATE, 2, &[16384, -16384, 0, 32767])).unwrap();
        assert_eq!(clip.samples, vec![0.5, -0.5, 0.0, 32767.0 / 32768.0]);
    }

    #[test]
    fn mono_plays_on_both_sides_and_a_lower_rate_is_stretched() {
        let clip = parse_wav(&wav(RATE / 2, 1, &[0, 16384])).unwrap();
        assert_eq!(clip.frames(), 4);
        // Halfway between the two samples, on both sides.
        assert_eq!(&clip.samples[2..4], &[0.25, 0.25]);
    }

    #[test]
    fn eight_bit_is_read_from_its_middle() {
        let mut bytes = wav(RATE, 1, &[]);
        // Rewrite as 8 bit with two samples: silence and full.
        let fmt = bytes.windows(4).position(|w| w == b"fmt ").unwrap();
        bytes[fmt + 8 + 14] = 8;
        let data = bytes.windows(4).position(|w| w == b"data").unwrap();
        bytes[data + 4..data + 8].copy_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&[128, 255]);
        let clip = parse_wav(&bytes).unwrap();
        assert_eq!(clip.samples[0], 0.0);
        assert!(clip.samples[2] > 0.99);
    }

    #[test]
    fn what_is_not_a_pcm_wav_is_refused() {
        assert!(parse_wav(b"OggS").is_err());
        let mut float = wav(RATE, 1, &[0]);
        let fmt = float.windows(4).position(|w| w == b"fmt ").unwrap();
        float[fmt + 8] = 3;
        assert!(parse_wav(&float).unwrap_err().contains("not PCM"));
        assert!(pcm(RATE, 6, &[0; 6]).is_err());
    }

    fn mixer_with(samples: Vec<f32>) -> Mixer {
        let mut m = Mixer::new();
        m.add_clip(1, Clip { samples });
        m
    }

    fn play(m: &mut Mixer, voice: u8, gain: f32, pan: f32, looped: bool) {
        m.apply(&SoundOp::Play {
            clip: 1,
            voice,
            gain,
            pan,
            looped,
        });
    }

    #[test]
    fn a_clip_plays_once_and_its_voice_is_freed() {
        let mut m = mixer_with(vec![0.5, 0.5, 0.5, 0.5]);
        play(&mut m, 0, 1.0, 0.0, false);
        let mut out = [0.0; 8];
        m.mix(&mut out);
        let side = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
        assert!((out[0] - side).abs() < 1e-6 && (out[3] - side).abs() < 1e-6);
        assert_eq!(&out[4..], &[0.0; 4], "it ended");
        assert!(!m.playing());
    }

    #[test]
    fn a_looped_clip_starts_again_until_it_is_stopped() {
        let mut m = mixer_with(vec![1.0, 1.0]);
        play(&mut m, 2, 1.0, 1.0, true);
        let mut out = [0.0; 6];
        m.mix(&mut out);
        // Panned right: nothing left, all of it right, every frame.
        assert!(
            out.chunks(2)
                .all(|p| p[0].abs() < 1e-6 && (p[1] - 1.0).abs() < 1e-6)
        );
        m.apply(&SoundOp::Stop { voice: 2 });
        m.mix(&mut out);
        assert_eq!(out, [0.0; 6]);
    }

    #[test]
    fn voices_add_up_and_are_clipped() {
        let mut m = mixer_with(vec![1.0, 1.0]);
        play(&mut m, 0, 1.0, -1.0, true);
        play(&mut m, 1, 1.0, -1.0, true);
        let mut out = [0.0; 2];
        m.mix(&mut out);
        assert_eq!(out[0], 1.0, "two full sounds are clipped to full");
        m.apply(&SoundOp::Set {
            voice: 0,
            gain: 0.0,
            pan: 0.0,
        });
        m.apply(&SoundOp::Set {
            voice: 1,
            gain: 0.25,
            pan: -1.0,
        });
        m.mix(&mut out);
        assert!((out[0] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn a_voice_or_clip_that_is_not_there_is_ignored() {
        let mut m = mixer_with(vec![1.0, 1.0]);
        play(&mut m, MAX_VOICES, 1.0, 0.0, false);
        m.apply(&SoundOp::Play {
            clip: 9,
            voice: 0,
            gain: 1.0,
            pan: 0.0,
            looped: false,
        });
        assert!(!m.playing());
        m.apply(&SoundOp::Stop { voice: 200 });
    }

    #[test]
    fn gain_and_pan_that_are_not_numbers_are_silence_and_the_middle() {
        assert_eq!(sides(f32::NAN, 0.0), (0.0, 0.0));
        let (l, r) = sides(1.0, f32::INFINITY);
        assert!((l - r).abs() < 1e-6);
        let (l, r) = sides(4.0, -1.0);
        assert!(
            (l - 1.0).abs() < 1e-6 && r.abs() < 1e-6,
            "louder than full is full"
        );
    }

    #[test]
    fn without_a_device_sound_takes_ops_and_is_silent() {
        let s = Sound::open(None, mixer_with(vec![1.0, 1.0]));
        s.apply(&[SoundOp::Play {
            clip: 1,
            voice: 0,
            gain: 1.0,
            pan: 0.0,
            looped: true,
        }]);
        assert!(s.mixer.lock().unwrap().playing());
        drop(s);
    }
}

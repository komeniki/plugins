//! The playing sound, decoded to mono at Discord's rate.

use std::{
   io::Cursor,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   vec,
};

use symphonia::core::{
   codecs::{
      audio::AudioDecoderOptions,
      registry::CodecRegistry,
   },
   formats::{
      FormatOptions,
      TrackType,
      probe::Hint,
   },
   io::MediaSourceStream,
   meta::MetadataOptions,
};
use symphonia_opus::OpusDecoder;

/// Samples per second in Discord's voice.
pub const RATE: usize = 48_000;
/// Against a voice at 1.
const GAIN: f32 = 0.5;

/// Read by [`crate::gate`]'s stub too.
pub static PLAYING: AtomicBool = AtomicBool::new(false);
static SOUND: Mutex<Option<vec::IntoIter<f32>>> = Mutex::new(None);

fn decode(file: Vec<u8>) -> Result<Vec<f32>, symphonia::core::errors::Error> {
   use symphonia::core::errors::Error;

   let mut codecs = CodecRegistry::new();
   symphonia::default::register_enabled_codecs(&mut codecs);
   codecs.register_audio_decoder::<OpusDecoder>();
   let mut format = symphonia::default::get_probe().probe(
      &Hint::new(),
      MediaSourceStream::new(Box::new(Cursor::new(file)), Default::default()),
      FormatOptions::default(),
      MetadataOptions::default(),
   )?;
   let track = format
      .default_track(TrackType::Audio)
      .ok_or(Error::Unsupported("no audio"))?;
   let params = track
      .codec_params
      .as_ref()
      .and_then(|params| params.audio())
      .ok_or(Error::Unsupported("unknown codec"))?;
   let mut decoder = codecs.make_audio_decoder(params, &AudioDecoderOptions::default())?;
   let (mut samples, mut block, mut rate) = (Vec::new(), Vec::<f32>::new(), RATE as u32);
   while let Ok(Some(packet)) = format.next_packet() {
      // A damaged packet is skipped.
      let Ok(audio) = decoder.decode(&packet) else {
         continue;
      };
      rate = audio.spec().rate();
      let channels = audio.spec().channels().count();
      audio.copy_to_vec_interleaved(&mut block);
      samples.extend(
         block
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32),
      );
   }
   let step = f64::from(rate) / RATE as f64;
   Ok((0..)
      .map_while(|index| {
         let at = f64::from(index) * step;
         let &[from, to] = samples.get(at as usize..at as usize + 2)? else {
            return None;
         };
         Some(from + (to - from) * at.fract() as f32)
      })
      .collect())
}

/// Plays `file` in place of whatever plays.
pub fn play(file: &[u8]) -> Result<(), String> {
   let mut samples = decode(file.to_vec()).map_err(|err| err.to_string())?;
   if samples.is_empty() {
      return Err("the sound is empty".to_owned());
   }
   // A listener that gets nothing after a sound's last frame cuts its end off.
   samples.resize(samples.len() + RATE / 5, 0.0);
   let mut sound = SOUND.lock().unwrap_or_else(PoisonError::into_inner);
   *sound = Some(samples.into_iter());
   PLAYING.store(true, Ordering::Relaxed);
   Ok(())
}

/// Adds the sound to `block`, a voice of `channels`.
pub fn mix(block: &mut [f32], channels: usize) {
   let mut sound = SOUND.lock().unwrap_or_else(PoisonError::into_inner);
   for frame in block.chunks_exact_mut(channels) {
      let Some(sample) = sound.as_mut().and_then(Iterator::next) else {
         PLAYING.store(false, Ordering::Relaxed);
         return;
      };
      for out in frame {
         *out = (*out + sample * GAIN).clamp(-1.0, 1.0);
      }
   }
}

#[test]
fn a_sound_is_resampled_mixed_and_followed_by_silence() {
   let samples = [0_i16, 16_384, 0, 0];
   let mut wav = b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
   wav.extend(24_000_u32.to_le_bytes());
   wav.extend(48_000_u32.to_le_bytes());
   wav.extend(b"\x02\0\x10\0data\x08\0\0\0");
   wav.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
   play(&wav).unwrap();

   let mut block = [0.0, 0.0, 0.9, -0.5, 0.0, 1.0];
   mix(&mut block, 2);
   assert_eq!(block, [0.0, 0.0, 1.0, -0.375, 0.25, 1.0]);
   mix(&mut [0.0; RATE / 5], 1);
   assert!(PLAYING.load(Ordering::Relaxed));
   mix(&mut [0.0; 960], 1);
   assert!(!PLAYING.load(Ordering::Relaxed));
   assert!(play(b"not a sound").is_err());
}

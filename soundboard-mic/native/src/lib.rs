//! Plays a soundboard sound into the voice Discord sends.
//!
//! `discord_media_core.dll` hands each 20 ms of microphone to
//! `opus_encode_float` after noise suppression, echo cancellation and gain
//! control, so a sound mixed in there is neither filtered nor cancelled.
//! [`gate`] keeps Discord sending while it plays.

#![cfg(all(windows, target_arch = "x86_64"))]

mod gate;
mod locate;
mod sound;

use std::{
   ffi::c_void,
   mem,
   panic::catch_unwind,
   ptr,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         AtomicPtr,
         Ordering,
      },
   },
   thread,
   time::Duration,
};

use phoenix_hook::image::Image;

/// The [`Api`] version this library reads.
const ABI_VERSION: u32 = 1;

/// The prefix of `phoenix_runtime::native::Api` through the last field we use.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Api {
   version: u32,
   context: usize,
   log:     unsafe extern "C" fn(context: usize, level: u32, text: *const u8, len: usize),
   hook: unsafe extern "C" fn(
      context: usize,
      target: *mut c_void,
      detour: *mut c_void,
      original: *mut *mut c_void,
   ) -> i32,
}

type Reply = unsafe extern "C" fn(slot: *mut c_void, bytes: *const u8, len: usize);
type Encode = unsafe extern "C" fn(*const u8, *const f32, i32, *mut u8, i32) -> i32;

static ENCODER: OnceLock<locate::Encoder> = OnceLock::new();
static ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static HOOKED: AtomicBool = AtomicBool::new(false);

/// 120 ms of stereo at 48 kHz, the most `opus_encode_float` takes.
const LONGEST: usize = 5760 * 2;

/// # Safety
///
/// Called by Discord as `opus_encode_float`: `pcm` holds `frames` frames of
/// `encoder`'s channels.
unsafe extern "C" fn encode(
   encoder: *const u8,
   pcm: *const f32,
   frames: i32,
   out: *mut u8,
   max: i32,
) -> i32 {
   // SAFETY: Sunbird stored the original's entry before the hook could run.
   let original =
      unsafe { mem::transmute::<*mut c_void, Encode>(ORIGINAL.load(Ordering::Acquire)) };
   if sound::PLAYING.load(Ordering::Relaxed)
      && let Some(at) = ENCODER.get()
   {
      // SAFETY: both are 32-bit ints inside the encoder, at the offsets
      // `opus_encode_float` reads them from.
      let [channels, rate] = [at.channels, at.rate]
         .map(|at| unsafe { encoder.add(at).cast::<u32>().read_unaligned() as usize });
      let len = usize::try_from(frames).unwrap_or(0) * channels;
      if (1..=2).contains(&channels) && rate == sound::RATE && len <= LONGEST {
         let mut block = [0.0; LONGEST];
         // SAFETY: `pcm` holds `len` samples, which fit `block`.
         unsafe { ptr::copy_nonoverlapping(pcm, block.as_mut_ptr(), len) };
         sound::mix(&mut block[..len], channels);
         // SAFETY: the same call with the mixed block in place of `pcm`.
         return unsafe { original(encoder, block.as_ptr(), frames, out, max) };
      }
   }
   // SAFETY: the arguments Discord passed.
   unsafe { original(encoder, pcm, frames, out, max) }
}

impl Api {
   fn log(&self, level: u32, text: &str) {
      // SAFETY: Sunbird reads the text only for this call.
      unsafe { (self.log)(self.context, level, text.as_ptr(), text.len()) };
   }

   fn start(&self) -> Result<(), String> {
      // Discord loads it with its voice engine, some time after it starts.
      let image = loop {
         // SAFETY: Discord never unloads the modules this reads.
         let images = unsafe { Image::loaded() };
         if let Some(image) = images
            .into_iter()
            .find(|image| image.file_name() == "discord_media_core.dll")
         {
            break image;
         }
         thread::sleep(Duration::from_secs(1));
      };
      let encoder = locate::encoder(&image)?;
      let _ = ENCODER.set(encoder);
      // SAFETY: the target matched `opus_encode_float`, whose ABI `encode` has.
      let status = unsafe {
         (self.hook)(
            self.context,
            ptr::with_exposed_provenance_mut(encoder.addr),
            encode as *mut c_void,
            ORIGINAL.as_ptr(),
         )
      };
      if status != 0 {
         return Err(format!("Sunbird refused the hook ({status})"));
      }
      HOOKED.store(true, Ordering::Release);
      gate::install(image).map_err(|err| format!("sounds only play while you talk: {err}"))
   }
}

/// # Safety
///
/// `api` is null or points to Sunbird's versioned table for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sunbird_native_init(api: *const Api) -> i32 {
   // SAFETY: every host table begins with the version.
   if api.is_null() || unsafe { (*api).version } != ABI_VERSION {
      return -1;
   }
   // SAFETY: a version 1 host supplies this prefix, whose functions stay valid
   // until the plugin unloads.
   let api = unsafe { *api };
   thread::spawn(move || {
      if let Err(err) = api.start() {
         api.log(1, &err);
      }
   });
   0
}

/// Sunbird takes its own hooks off.
#[unsafe(no_mangle)]
pub extern "C" fn sunbird_native_unload() {
   let _ = catch_unwind(|| {
      sound::PLAYING.store(false, Ordering::Relaxed);
      gate::remove();
   });
}

/// Plays the MP3, Ogg or WAV file in `arg` and replies with why it can't, or
/// nothing.
///
/// # Safety
///
/// `arg` holds `len` readable bytes, and `reply` and `slot` are the ones
/// Sunbird passed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sunbird_soundboard_play(
   arg: *const u8,
   len: usize,
   reply: Reply,
   slot: *mut c_void,
) {
   // SAFETY: Sunbird passes `len` readable bytes.
   let bytes = unsafe { std::slice::from_raw_parts(arg, len) };
   let played = catch_unwind(|| {
      if !HOOKED.load(Ordering::Acquire) {
         return Err("the voice engine isn't hooked".to_owned());
      }
      sound::play(bytes)
   });
   let error = played
      .unwrap_or_else(|_| Err("the decoder panicked".to_owned()))
      .err()
      .unwrap_or_default();
   // SAFETY: Sunbird copies the text before returning.
   unsafe { reply(slot, error.as_ptr(), error.len()) };
}

//! Plays soundboard sounds through your microphone. A press is dropped before
//! Discord sends it, and the native library (`native/`) mixes the sound into
//! your voice. When that fails the press is sent after all.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::HashMap,
};

use exports::sunbird::plugin::discord_write_handler::RequestVerdict;
use sunbird::plugin::{
   discord::{
      Endpoint,
      Interceptor,
      Method,
      Pattern,
      Request,
      Route,
   },
   discord_write::{
      Write,
      WriteMethod,
      intercept_requests,
      send,
   },
   entities::Body,
   host::defer,
   http::{
      self,
      fetch,
   },
   log::{
      Level,
      write,
   },
   native,
   ui::toast,
};

/// The native library, pinned by hash. Set when building, so a release and the
/// library it was built with always match.
const LIBRARY: Option<(&str, &str)> = match (
   option_env!("SOUNDBOARD_MIC_NATIVE_WINDOWS_X86_64_URL"),
   option_env!("SOUNDBOARD_MIC_NATIVE_WINDOWS_X86_64_SHA256"),
) {
   (Some(url), Some(sha256)) => Some((url, sha256)),
   _ => None,
};

thread_local! {
   static PRESSES: RefCell<Option<Interceptor>> = const { RefCell::new(None) };
   static LOADED: Cell<Option<u32>> = const { Cell::new(None) };
   /// Dropped presses by sound, until `deferred` plays them.
   static DROPPED: RefCell<HashMap<u64, Write>> = RefCell::new(HashMap::new());
   /// Lets a press sent after all through.
   static SENDING: Cell<bool> = const { Cell::new(false) };
}

async fn play(library: u32, sound: u64) -> Result<(), String> {
   let file = fetch(http::Request {
      method:  http::Method::Get,
      url:     format!("https://cdn.discordapp.com/soundboard-sounds/{sound}"),
      headers: Vec::new(),
      body:    None,
   })
   .await
   .map_err(|err| format!("{err:?}"))?;
   if file.status != 200 {
      return Err(format!("HTTP {}", file.status));
   }
   match native::call(library, "sunbird_soundboard_play", &file.body)? {
      Some(error) if !error.is_empty() => Err(String::from_utf8_lossy(&error).into_owned()),
      _ => Ok(()),
   }
}

struct SoundboardMic;

#[sunbird_sdk::plugin(
   grants: [discord_write, http, native],
   description: "Plays soundboard sounds through your microphone instead of Discord's soundboard",
   version: "0.1.0",
   author: "komeniki",
   platform: ["windows-x86_64"],
   warning: "Downloads and runs native code inside Discord to mix sounds into your voice",
)]
impl Plugin for SoundboardMic {
   async fn init() -> Result<(), String> {
      let (url, sha256) = LIBRARY.ok_or("no native library for this platform in this build")?;
      LOADED.set(Some(native::load(url.to_owned(), sha256.to_owned()).await?));
      PRESSES.set(Some(intercept_requests(0, &Route {
         method:   Some(Method::Post),
         endpoint: Endpoint::Path(Pattern {
            prefix: "/channels/".to_owned(),
            suffix: Some("/send-soundboard-sound".to_owned()),
         }),
      })));
      Ok(())
   }

   fn discord_request(_tag: u32, request: Request, body: &Body) -> RequestVerdict {
      let Some(json) = body.json().filter(|_| !SENDING.get()) else {
         return RequestVerdict::Keep;
      };
      let Some(sound) = json.get("sound_id").and_then(|id| id.unsigned()) else {
         return RequestVerdict::Keep;
      };
      DROPPED.with_borrow_mut(|dropped| {
         dropped.insert(sound, Write {
            method: WriteMethod::Post,
            path:   request.path,
            body:   Some(json.to_text()),
         })
      });
      defer(0, sound);
      RequestVerdict::Drop
   }

   async fn deferred(_tag: u32, sound: u64) {
      let press = DROPPED.with_borrow_mut(|dropped| dropped.remove(&sound));
      let (Some(press), Some(library)) = (press, LOADED.get()) else {
         return;
      };
      if let Err(err) = play(library, sound).await {
         write(Level::Warn, &format!("sound {sound}: {err}"));
         SENDING.set(true);
         let sent = send(press).await;
         SENDING.set(false);
         toast(if sent.is_ok() {
            "Discord's soundboard played the sound, since your microphone couldn't"
         } else {
            "Couldn't play the sound"
         });
      }
   }
}

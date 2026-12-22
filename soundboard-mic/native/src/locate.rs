//! Finds what this library patches in `discord_media_core.dll`, each by the one
//! place its instructions match.

use phoenix_hook::{
   image::Image,
   pattern::Pattern,
};

/// `opus_encode_float`, as the compiler lays out its first instructions. Their
/// open displacements are `OpusEncoder`'s `Fs` (at 29), `variable_duration` and
/// `application` (at 48), which `channels` follows.
const ENCODER: Pattern = Pattern::new(
   "48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 57 48 83 EC 70 41 8B D8 49 8B E9 44 8B 89 ?? 00 \
    00 00 48 8B FA 44 8B 81 ?? 00 00 00 48 8B F1 8B 49 ?? 8B D3",
);

/// The voice frame handler reading whether the user is speaking:
///
/// ```text
/// movzx reg, byte ptr [r12 + speaking]   ; the 17 bytes replaced
/// mov   rax, qword ptr [r12 + state]
/// movzx ecx, byte ptr [rax + pending]
/// test  cl, cl
/// movzx r9d, byte ptr [rbp + voiced]     ; this frame holds a voice
/// ```
const GATE: Pattern = Pattern::new(
   "45 0F B6 ?? 24 ?? ?? 00 00 49 8B 84 24 ?? ?? 00 00 0F B6 88 ?? ?? 00 00 84 C9 44 0F B6 8D ?? \
    ?? 00 00",
);

#[derive(Clone, Copy, Debug)]
pub struct Encoder {
   pub addr:     usize,
   /// Where `OpusEncoder` keeps both.
   pub channels: usize,
   pub rate:     usize,
}

#[derive(Debug)]
pub struct Gate {
   pub addr:     usize,
   pub original: [u8; 17],
   /// The displacement of `voiced`.
   pub voiced:   [u8; 4],
   /// The low 3 bits of `reg`, one of r8d to r15d.
   pub register: u8,
}

fn one(image: &Image<'_>, pattern: Pattern, what: &str) -> Result<usize, String> {
   match image.scan(pattern)[..] {
      [addr] => Ok(addr),
      ref found => Err(format!("{what} matched {} times", found.len())),
   }
}

fn read<const N: usize>(image: &Image<'_>, addr: usize) -> Result<[u8; N], String> {
   image
      .read(addr, N)
      .and_then(|bytes| bytes.try_into().ok())
      .ok_or_else(|| format!("can't read {addr:#x}"))
}

pub fn encoder(image: &Image<'_>) -> Result<Encoder, String> {
   let addr = one(image, ENCODER, "opus_encode_float")?;
   let [rate] = read(image, addr + 29)?;
   let [application] = read(image, addr + 48)?;
   Ok(Encoder {
      addr,
      channels: usize::from(application) + 4,
      rate: usize::from(rate),
   })
}

pub fn gate(image: &Image<'_>) -> Result<Gate, String> {
   let addr = one(image, GATE, "the speaking check")?;
   let original = read::<17>(image, addr)?;
   // `[r12 + disp32]`, into any register but r12, which the next instruction
   // reads.
   let register = original[3] >> 3 & 7;
   if original[3] & 0xC7 != 0x84 || register == 4 {
      return Err("the speaking check has another form".to_owned());
   }
   Ok(Gate {
      addr,
      original,
      voiced: read(image, addr + 30)?,
      register,
   })
}

/// `DISCORD_EXE=<path to Discord.exe> cargo test --release -- --ignored`.
#[test]
#[ignore = "needs a Discord executable in DISCORD_EXE"]
fn locates_on_discord() {
   let path = std::path::PathBuf::from(std::env::var_os("DISCORD_EXE").unwrap())
      .with_file_name("discord_media_core.dll");
   let data = std::fs::read(&path).unwrap();
   let file = phoenix_sigs::file::BinaryFile::parse(path.to_str().unwrap(), &data).unwrap();
   eprintln!("{:x?}", encoder(file.image()).unwrap());
   eprintln!("{:x?}", gate(file.image()).unwrap());
}

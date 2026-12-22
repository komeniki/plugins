//! Keeps Discord sending voice while a sound plays.
//!
//! Discord encodes every block of the microphone but drops the packets unless
//! it hears the user speak. Where the voice frame handler reads that, a stub
//! answers yes while a sound plays, and marks the frame as holding a voice,
//! without which nothing is sent until the user has spoken once.

use std::{
   ffi::c_void,
   ptr,
   sync::{
      Mutex,
      PoisonError,
   },
};

use phoenix_hook::image::Image;

use crate::{
   locate::{
      self,
      Gate,
   },
   sound,
};

static PATCHED: Mutex<Option<(Image<'static>, Gate)>> = Mutex::new(None);

unsafe extern "system" {
   fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
}

const COMMIT_AND_RESERVE: u32 = 0x3000;
const EXECUTE_READ_WRITE: u32 = 0x40;

/// `jmp [rip]`, to the address after it.
fn jump(to: usize) -> Vec<u8> {
   [&[0xFF, 0x25, 0, 0, 0, 0][..], &to.to_le_bytes()].concat()
}

/// What the patch jumps to: the two instructions it replaced, and between them
/// the forced values while the byte at `playing` isn't 0.
fn stub(gate: &Gate, playing: usize) -> Vec<u8> {
   let (flag, state) = gate.original.split_at(9);
   [
      flag,
      // mov rax, playing. `state` loads rax again below.
      &[0x48, 0xB8],
      &playing.to_le_bytes(),
      // cmp byte ptr [rax], 0; je state
      &[0x80, 0x38, 0, 0x74, 13],
      // mov reg, 1
      &[0x41, 0xB8 + gate.register, 1, 0, 0, 0],
      // mov byte ptr [rbp + voiced], 1
      &[0xC6, 0x85],
      &gate.voiced,
      &[1],
      state,
      &jump(gate.addr + gate.original.len()),
   ]
   .concat()
}

pub fn install(image: Image<'static>) -> Result<(), String> {
   let gate = locate::gate(&image)?;
   let code = stub(&gate, sound::PLAYING.as_ptr() as usize);
   // SAFETY: a fresh allocation, which `code` fits. It stays for good, since a
   // thread can be in it when the plugin unloads.
   let memory = unsafe {
      let memory = VirtualAlloc(
         ptr::null_mut(),
         code.len(),
         COMMIT_AND_RESERVE,
         EXECUTE_READ_WRITE,
      )
      .cast::<u8>();
      if memory.is_null() {
         return Err("no memory for the stub".to_owned());
      }
      ptr::copy_nonoverlapping(code.as_ptr(), memory, code.len());
      memory
   };
   let mut patch = jump(memory as usize);
   // A 3-byte nop fills the 17.
   patch.extend([0x0F, 0x1F, 0]);
   // SAFETY: the site runs once per 20 ms of a call, so a thread inside it at
   // that moment is unlikely, though possible.
   unsafe { image.write_code(gate.addr, &patch) }.map_err(|err| err.to_string())?;
   *PATCHED.lock().unwrap_or_else(PoisonError::into_inner) = Some((image, gate));
   Ok(())
}

pub fn remove() {
   let patched = PATCHED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .take();
   if let Some((image, gate)) = patched {
      // SAFETY: as in `install`, with the bytes it replaced.
      let _ = unsafe { image.write_code(gate.addr, &gate.original) };
   }
}

#[test]
fn the_stub_forces_both_values_between_the_instructions_it_replaced() {
   let gate = Gate {
      addr:     0x7000,
      // movzx r11d, byte ptr [r12 + 0xc20]; mov rax, qword ptr [r12 + 0x7b8]
      original: [
         0x45, 0x0F, 0xB6, 0x9C, 0x24, 0x20, 0x0C, 0, 0, 0x49, 0x8B, 0x84, 0x24, 0xB8, 0x07, 0, 0,
      ],
      voiced:   [0xA0, 0x26, 0, 0],
      register: 3,
   };
   let text = phoenix_hook::x86::disasm(&stub(&gate, 0x1122), 0x1000, 8)
      .into_iter()
      .map(|line| line.text)
      .collect::<Vec<_>>();
   assert_eq!(text, [
      "movzx r11d,byte ptr [r12+0C20h]",
      "mov rax,1122h",
      "cmp byte ptr [rax],0",
      "je short 0000000000001025h",
      "mov r11d,1",
      "mov byte ptr [rbp+26A0h],1",
      "mov rax,[r12+7B8h]",
      "jmp qword ptr [1033h]",
   ]);
   assert!(stub(&gate, 0x1122).ends_with(&0x7011_usize.to_le_bytes()));
}

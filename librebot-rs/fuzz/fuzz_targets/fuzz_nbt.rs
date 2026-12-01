#![no_main]
//! Fuzz du parser NBT : parse + text ne doivent jamais paniquer.
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut s: &[u8] = data;
    if let Some(n) = librebot_rs::nbt::parse(&mut s) {
        let _ = librebot_rs::nbt::text(&n);
    }
});

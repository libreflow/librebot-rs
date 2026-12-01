#![no_main]
//! Fuzz du lecteur Body : toutes les lectures chaînées sur un buffer arbitraire
//! doivent rester bornées (jamais de panic, jamais de slice hors limites).
use libfuzzer_sys::fuzz_target;
use librebot_rs::protocol::Body;

fuzz_target!(|data: &[u8]| {
    let mut b = Body(data);
    let mut i = 0u32;
    while !b.rest().is_empty() {
        i += 1;
        match i % 12 {
            0 => { let _ = b.varint(); }
            1 => { let _ = b.u8(); }
            2 => { let _ = b.i16(); }
            3 => { let _ = b.u16(); }
            4 => { let _ = b.bool(); }
            5 => { let _ = b.i32(); }
            6 => { let _ = b.i64(); }
            7 => { let _ = b.f32(); }
            8 => { let _ = b.f64(); }
            9 => { let _ = b.position(); }
            10 => { let _ = b.string(); }
            _ => { let _ = b.take(13); }
        }
    }
});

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
            1 => { let _ = b.varlong(); }
            2 => { let _ = b.i64(); }
            3 => { let _ = b.f64(); }
            4 => { let _ = b.position(); }
            5 => { let _ = b.string(); }
            6 => { let _ = b.count(); }
            7 => { let _ = b.i32(); }
            8 => { let _ = b.f32(); }
            9 => { b.skip(7); }
            10 => { let _ = b.take(13); }
            _ => { let _ = b.u16(); }
        }
    }
});

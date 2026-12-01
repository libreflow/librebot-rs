#![no_main]
//! Fuzz du parser de trames réseau : aucune entrée ne doit provoquer de panic
//! (le protocole est la surface d'attaque principale d'un client natif).
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = librebot_rs::protocol::try_parse_frame(data, false);
    let _ = librebot_rs::protocol::try_parse_frame(data, true);
});

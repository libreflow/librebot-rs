use std::io::{Read, Write};
use std::net::TcpStream;

use librebot_rs::protocol::decode_varint;

fn varint(mut n: i32, out: &mut Vec<u8>) {
    loop {
        let b = (n & 0x7F) as u8;
        n >>= 7;
        if n != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            break;
        }
    }
}

fn main() {
    let mut s = TcpStream::connect("127.0.0.1:58654").expect("connect");
    s.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();

    let host = b"127.0.0.1";
    let mut hs = Vec::new();
    varint(767, &mut hs);
    varint(host.len() as i32, &mut hs);
    hs.extend_from_slice(host);
    hs.extend_from_slice(&58654u16.to_be_bytes());
    varint(1, &mut hs); // next state = 1 (status)
    let mut pkt = Vec::new();
    varint(0, &mut pkt);
    pkt.extend_from_slice(&hs);
    let mut framed = Vec::new();
    varint(pkt.len() as i32, &mut framed);
    framed.extend_from_slice(&pkt);
    s.write_all(&framed).unwrap();

    let req = vec![0x01, 0x00];
    s.write_all(&req).unwrap();

    let mut buf = [0u8; 4096];
    match s.read(&mut buf) {
        Ok(n) => {
            println!("STATUS RESPONSE ({} octets):", n);
            println!(
                "Hex: {}",
                buf[..n.min(500)]
                    .iter()
                    .map(|b| format!("{:02x}", b))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let data: &[u8] = &buf[..n];
            // Parse borné : curseur sur &[u8], decode_varint réutilisé et
            // slice via get() — jamais d'index direct data[i] ni data[i..i+len].
            let mut cur: &[u8] = data;
            let _frame_len = decode_varint(&mut cur); // longueur de la trame
            let _packet_id = decode_varint(&mut cur); // id du paquet (0 = réponse status)
            let len = decode_varint(&mut cur).max(0) as usize; // longueur de la chaîne JSON
            match cur.get(..len) {
                Some(j) => println!("JSON: {}", String::from_utf8_lossy(j)),
                None => println!(
                    "JSON tronqué : {} octets disponibles, {} annoncés",
                    cur.len(),
                    len
                ),
            }
        }
        Err(e) => println!("Erreur lecture: {}", e),
    }
}
